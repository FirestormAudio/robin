//! The build database that `robin compdb --build-database` writes: which target each source is part of, and which build
//! of a module each import means.
mod common;
#[path = "common/database.rs"]
mod database;
use common::{Space, stderr};
use database::{Database, texts, write};
use serde_json::Value;

/// The path of a unit's source from the workspace.
fn source(unit: &Value) -> &str {
    let (folder, file) = (unit["work-directory"].as_str().unwrap(), unit["source"].as_str().unwrap());
    file.strip_prefix(folder).map_or(file, |rest| &rest[1..])
}

fn sources(set: &Value) -> Vec<&str> {
    set["translation-units"].as_array().unwrap().iter().map(source).collect()
}

fn unit<'v>(set: &'v Value, file: &str) -> &'v Value {
    let units = set["translation-units"].as_array().unwrap();
    units.iter().find(|unit| source(unit) == file).unwrap_or_else(|| panic!("no {file} in {:?}", sources(set)))
}

/// The only set of `library` that is for others.
fn other<'d>(all: &'d Database, library: &str) -> &'d str {
    let names: Vec<&str> = all.names().into_iter().filter(|name| name.starts_with(&format!("{library}@"))).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    names[0]
}

fn has(list: &Value, text: &str) -> bool {
    texts(list).contains(&text)
}

#[test]
fn an_importer_sees_the_build_that_has_its_flags() {
    let s = Space::small();
    let all = Database::of(&s, &["debug"]);
    let (text, std) = (other(&all, "text"), other(&all, "std"));
    // `app` has no RTTI, and nothing imports `std` with it.
    assert_eq!(
        all.names().iter().map(|name| name.split('@').next().unwrap()).collect::<Vec<_>>(),
        ["app", "text", "std", "text"]
    );
    let mut seen = texts(&all.set("app")["visible-sets"]);
    seen.sort();
    assert_eq!(seen, [std, text]);
    assert!(has(&all.set(text)["baseline-arguments"], "-fno-rtti"));
    assert!(!has(&all.set("text")["baseline-arguments"], "-fno-rtti"));
    assert_eq!((&all.set(text)["family-name"], &all.set("text")["family-name"]), (&"text".into(), &"text".into()));

    // The library itself has all its sources, and others only what they can import.
    let own = all.set("text");
    assert_eq!(sources(own), ["text/src/length.cpp", "text/src/text.cppm", "text/src/words.cppm"]);
    assert_eq!(sources(all.set(text)), ["text/src/text.cppm", "text/src/words.cppm"]);
    let private = |file| unit(own, file)["private"].as_bool().unwrap();
    assert_eq!((private("text/src/text.cppm"), private("text/src/words.cppm")), (false, true));
    assert_eq!(texts(&unit(own, "text/src/length.cpp")["requires"]), ["text"]);
    assert!(unit(own, "text/src/text.cppm")["provides"]["text"].is_string());

    // What does not matter to importers is the source's own.
    let app = unit(all.set("app"), "app/app.cpp");
    assert_eq!(app["language"], "c++");
    assert!(has(&app["local-arguments"], "-Werror") && !has(&all.set("app")["baseline-arguments"], "-Werror"));
    assert!(texts(&app["local-arguments"]).iter().any(|argument| argument.contains("GREETING")));
}

#[test]
fn the_compile_commands_are_the_same_with_it_and_without() {
    let s = Space::small();
    Database::of(&s, &["debug"]);
    let with = s.read("compile_commands.json");
    std::fs::remove_file(s.root.join("build_database.json")).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    let out = command.args(["compdb", "debug", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(s.read("compile_commands.json"), with);
    // Without the option there is none.
    assert!(!s.root.join("build_database.json").exists());
}

#[test]
fn everything_compiles_by_what_the_file_says() {
    if common::only_clang("Robin builds no modules for editors then") {
        return;
    }
    let s = Space::small();
    s.put("prog/main.cpp", "import std;\nint main() {}\n");
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"text\"]\n");
    // Nothing imports this one.
    s.put("lone/lone.cppm", "export module lone;\nimport std;\n");
    s.put("lone/robin.toml", "[library.lone]\nsources = [\"*.cppm\"]\n");
    Database::of(&s, &["debug"]).compile_all();
}

#[test]
fn naming_files_ends_with_the_same_file() {
    let s = Space::small();
    // A source with flags of its own, and a module that nothing imports.
    s.put("lone/lone.cppm", "export module lone;\nimport std;\n");
    s.put("lone/odd.cpp", "import lone;\n");
    s.put(
        "lone/robin.toml",
        "[library.lone]\nsources = [\"*.cppm\", \"*.cpp\"]\nfiles.\"odd.cpp\".flags = [\"-fno-rtti\"]\n",
    );
    let whole = Database::of(&s, &["debug"]).0;
    let files = ["app/app.cpp", "text/src/length.cpp", "text/src/text.cppm", "text/src/words.cppm", "lone/lone.cppm"];
    for file in files {
        assert_eq!(Database::of(&s, &["debug", file]).0, whole, "{file}");
    }
    // One at a time, in the worst order.
    std::fs::remove_file(s.root.join("build_database.json")).unwrap();
    for file in files.iter().rev().chain(&["app/other.cpp", "lone/odd.cpp"]) {
        Database::of(&s, &["debug", file]);
    }
    assert_eq!(Database::read(&s).0, whole);
}

#[test]
fn naming_a_file_drops_what_no_longer_is() {
    let s = Space::small();
    let before = Database::of(&s, &["debug"]);
    let old = other(&before, "text").to_string();
    // `app` now takes the build that `text` has itself, and nothing wants the other.
    s.edit("app/robin.toml", "flags = [\"-fno-rtti\"]\n", "");
    Database::of(&s, &["debug", "text/src/text.cppm", "text/src/words.cppm", "app/app.cpp", "app/other.cpp"]);
    let after = Database::read(&s);
    assert!(!after.names().contains(&old.as_str()), "{:?}", after.names());
    assert!(texts(&after.set("app")["visible-sets"]).contains(&"text"));
    // Another build has other sets of these names.
    let all = Database::of(&s, &["release", "app/app.cpp"]);
    assert_eq!(sources(all.set("app")), ["app/app.cpp"]);
    assert!(has(&all.set("app")["baseline-arguments"], "-O2"));
}

#[test]
fn checkouts_differ_only_in_their_paths() {
    let (a, b) = (Space::small(), Space::small());
    let text = |s: &Space| {
        Database::of(s, &["debug"]);
        s.read("build_database.json").replace(&*s.root.to_string_lossy().replace('\\', "\\\\"), "ROOT")
    };
    assert_eq!(text(&a), text(&b));
}

#[test]
fn a_gcc_build_has_the_same_sets() {
    if !common::gcc() {
        return;
    }
    let s = Space::small();
    let all = Database::of(&s, &["debug"]);
    // Where a BMI could be, but there is none. No two are in the same place.
    let units = all.sets().iter().flat_map(|set| set["translation-units"].as_array().unwrap());
    let bmis: Vec<&str> = units
        .flat_map(|unit| unit["provides"].as_object().unwrap().values())
        .map(|bmi| bmi.as_str().unwrap())
        .collect();
    assert!(bmis.iter().all(|bmi| bmi.ends_with(".gcm") && !s.root.join(bmi).exists()), "{bmis:?}");
    assert_eq!(bmis.iter().collect::<std::collections::BTreeSet<_>>().len(), bmis.len());
}

#[test]
fn what_is_broken_is_still_listed() {
    let s = Space::small();
    s.edit("text/src/text.cppm", "export int length", "export itn length");
    s.put("app/other.cpp", "import nowhere;\n");
    let out = write(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let all = Database::read(&s);
    assert_eq!(texts(&unit(all.set("app"), "app/other.cpp")["requires"]), ["nowhere"]);
    let bmi = unit(all.set("text"), "text/src/text.cppm")["provides"]["text"].as_str().unwrap();
    assert!(!s.root.join(bmi).exists(), "{bmi}");
}

#[test]
fn a_file_it_cannot_read_stays_as_it_is() {
    let s = Space::small();
    for text in ["mine", "[]", "{\"version\": 2, \"sets\": []}", "{\"version\": 1}"] {
        s.put("build_database.json", text);
        let out = write(&s, &["debug", "app/other.cpp"]);
        assert_eq!(out.status.code(), Some(1), "{text}: {}", stderr(&out));
        assert!(stderr(&out).contains("no build database that Robin can read"), "{}", stderr(&out));
        assert_eq!(s.read("build_database.json"), text);
        assert!(!s.root.join("compile_commands.json").exists());
    }
    // Without files, it starts anew.
    Database::of(&s, &["debug"]);
}

#[test]
fn runs_at_once_keep_each_others_units() {
    let s = Space::small();
    let whole = Database::of(&s, &["debug"]).0;
    std::fs::remove_file(s.root.join("build_database.json")).unwrap();
    let files = ["app/app.cpp", "app/other.cpp", "text/src/length.cpp", "text/src/text.cppm", "text/src/words.cppm"];
    std::thread::scope(|scope| {
        for file in files {
            let s = &s;
            scope.spawn(move || assert!(write(s, &["debug", file]).status.success()));
        }
    });
    assert_eq!(Database::read(&s).0, whole);
}
