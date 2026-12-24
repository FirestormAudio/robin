//! Sources listed in a file, and `exclude`.
mod common;
use common::Space;
use robin::{manifest, resolve};
use std::collections::BTreeMap;

const ROOT: &str = r#"
[toolchain.t]
root = "/usr"
[platform.host]
toolchain = "t"
[profile.debug]
[profile.release]
[build.dev]
platform = "host"
profile = "debug"
[build.rel]
platform = "host"
profile = "release"
"#;

const FILES: [&str; 8] = [
    "app/main.cpp",
    "app/gui/a.cpp",
    "app/gui/a.h",
    "app/gui/deep/b.c",
    "app/gui/notes.txt",
    "app/gui/own/robin.toml",
    "app/gui/own/o.cpp",
    "app/util/u.cpp",
];

fn space(root: &str, app: &str, list: &str) -> Space {
    let s = Space::empty();
    s.put("robin.toml", &format!("{ROOT}{root}"));
    FILES.iter().for_each(|file| s.put(file, ""));
    s.put("app/robin.toml", app);
    s.put("app/list.txt", list);
    s
}

fn try_sources(s: &Space, build: &str, target: &str) -> robin::Result<Vec<String>> {
    let resolved = resolve::resolve(&manifest::load(&s.root)?, build, &BTreeMap::new())?;
    Ok(resolved.library(target).units.iter().map(|unit| unit.source.clone()).collect())
}

fn sources(s: &Space, build: &str, target: &str) -> Vec<String> {
    try_sources(s, build, target).unwrap()
}

fn error(s: &Space) -> String {
    try_sources(s, "dev", "x").unwrap_err().to_string()
}

const LISTED: &str = "[library.x]\nsources = [\"@list.txt\"]\n";

#[test]
fn a_list_has_files_folders_and_patterns() {
    let s = space("", LISTED, "\u{feff}# Those that are cold\r\n\r\n  gui/\r\nut*/*.cpp\r\n");
    assert_eq!(sources(&s, "dev", "x"), ["app/gui/a.cpp", "app/gui/deep/b.c", "app/util/u.cpp"]);
    s.put("app/list.txt", "main.cpp\n");
    assert_eq!(sources(&s, "dev", "x"), ["app/main.cpp"]);
}

#[test]
fn a_lists_paths_start_from_its_own_folder() {
    let s = space("[library.x]\nsources = [\"@app/list.txt\"]\n", "", "gui/\n");
    assert_eq!(sources(&s, "dev", "x"), ["app/gui/a.cpp", "app/gui/deep/b.c"]);
    let s = space("[library.x]\nsources = [\"@lists/x.txt\"]\n", "", "");
    s.put("lists/x.txt", "sub/\n");
    s.put("lists/sub/y.cpp", "");
    assert_eq!(sources(&s, "dev", "x"), ["lists/sub/y.cpp"]);
}

#[test]
fn a_mistake_in_a_list_has_its_line() {
    for (list, said) in [
        ("main.cpp\n# more\n\ngone.cpp\n", "app/list.txt:4: `gone.cpp` matches no file"),
        ("gone/\n", "app/list.txt:1: `gone/` has no sources"),
        ("main.cpp\ngui/own/\n", "app/list.txt:2: `gui/own/` has no sources"),
        ("gui/a.h\n", "app/list.txt:1: `gui/a.h` finds only headers"),
        ("@other.txt\n", "app/list.txt:1: `@other.txt`: a list cannot name another"),
        ("../../x.cpp\n", "app/list.txt:1: `../../x.cpp` is outside the workspace"),
        ("# nothing\n", "`@list.txt` lists nothing"),
    ] {
        let e = error(&space("", LISTED, list));
        assert!(e.starts_with("app/robin.toml: library `x`: sources: ") && e.contains(said), "{list}: {e}");
    }
    let e = error(&space("", "[library.x]\nsources = [\"@none.txt\"]\n", ""));
    assert!(e.contains("sources: app/none.txt: "), "{e}");
}

#[test]
fn exclude_takes_sources_away() {
    let both = "[library.x]\nsources = [\"**/*.cpp\", \"gui/deep/b.c\"]\nexclude = [\"@list.txt\", \"util/*\"]\n\
                [library.cold]\nsources = [\"@list.txt\"]\n";
    let s = space("", both, "gui/\n");
    assert_eq!(sources(&s, "dev", "x"), ["app/main.cpp"]);
    assert_eq!(sources(&s, "dev", "cold"), ["app/gui/a.cpp", "app/gui/deep/b.c"]);
}

#[test]
fn exclude_works_in_when_and_presets() {
    let root = "[preset.all]\nsources = [\"app/main.cpp\", \"app/util/u.cpp\", \"app/gui/a.cpp\"]\n\
                [preset.less]\nexclude = [\"app/gui/a.cpp\"]\n";
    let app = "[library.x]\nuse = [\"all\"]\nwhen.release.exclude = [\"util/u.cpp\"]\n\
               [library.y]\nuse = [\"all\", \"less\"]\n[library.z]\nvariant_of = \"y\"\nflags = [\"-O1\"]\n";
    let s = space(root, app, "");
    assert_eq!(sources(&s, "dev", "x"), ["app/main.cpp", "app/util/u.cpp", "app/gui/a.cpp"]);
    assert_eq!(sources(&s, "rel", "x"), ["app/main.cpp", "app/gui/a.cpp"]);
    // Also what comes from elsewhere, and in a variant.
    assert_eq!(sources(&s, "dev", "y"), ["app/main.cpp", "app/util/u.cpp"]);
    assert_eq!(sources(&s, "dev", "z"), ["app/main.cpp", "app/util/u.cpp"]);
}

#[test]
fn an_exclude_that_takes_nothing_away_is_an_error() {
    let app = "[library.x]\nsources = [\"main.cpp\"]\nexclude = [\"@list.txt\"]\n";
    let e = error(&space("", app, "main.cpp\ngui/\n"));
    assert!(e.contains("library `x`: exclude: app/list.txt:2: `gui/` takes none of its sources away"), "{e}");
    let app = "[library.x]\nuse = [\"less\"]\nsources = [\"main.cpp\"]\n";
    let e = error(&space("[preset.less]\nexclude = [\"app/util/u.cpp\"]\n", app, ""));
    assert!(e.contains("library `x`: exclude: `app/util/u.cpp` takes none of its sources away"), "{e}");
    let app = "[library.x]\nsources = [\"main.cpp\"]\nexclude = [\"gone.cpp\"]\n";
    let e = error(&space("", app, ""));
    assert!(e.contains("exclude: `gone.cpp` matches no file"), "{e}");
}

#[test]
fn settings_for_an_excluded_source_are_an_error() {
    let app = "[library.x]\nsources = [\"*.cpp\", \"util/u.cpp\"]\nexclude = [\"main.cpp\"]\nfiles.\"main.cpp\".flags = [\"-w\"]\n";
    let e = error(&space("", app, ""));
    assert!(e.contains("files.\"app/main.cpp\" matches none of its sources"), "{e}");
}

#[test]
fn a_changed_list_changes_the_build() {
    let s = Space::small();
    s.put("cold/robin.toml", "[library.cold]\nsources = [\"@list.txt\"]\n");
    s.put("cold/list.txt", "one.cpp\n");
    for name in ["one", "two", "more/three"] {
        s.put(&format!("cold/{name}.cpp"), &format!("int {}() {{ return 1; }}\n", name.replace('/', "_")));
    }
    let compiled = |s: &Space| -> Vec<String> {
        let all = s.build(&["debug:cold"]).list();
        all.into_iter().filter_map(|ran| ran.strip_prefix("compile ").map(String::from)).collect()
    };
    assert_eq!(compiled(&s), ["cold/one.cpp"]);
    s.put("cold/list.txt", "one.cpp\nmore/\n");
    assert_eq!(compiled(&s), ["cold/more/three.cpp"]);
    s.put("cold/more/four.cpp", "int four() { return 4; }\n");
    assert_eq!(compiled(&s), ["cold/more/four.cpp"]);
    assert!(s.build(&["debug:cold"]).ran.is_empty());
}

#[test]
fn what_a_preset_excludes_is_no_source() {
    let less = "[preset.less]\nexclude = [\"app/util/u.cpp\"]\n";
    let app = "[library.x]\nuse = [\"less\"]\nsources = [\"main.cpp\", \"util/u.cpp\"]\n";
    let s = space(less, app, "");
    assert_eq!(sources(&s, "dev", "x"), ["app/main.cpp"]);
    s.put("app/robin.toml", &format!("{app}files.\"util/*.cpp\".flags = [\"-w\"]\n"));
    assert!(error(&s).contains("files.\"app/util/*.cpp\" matches none of its sources"), "{}", error(&s));
}

#[test]
fn excluding_every_source_is_an_error() {
    let s = space("", "[library.x]\nsources = [\"main.cpp\"]\nexclude = [\"*.cpp\"]\n", "");
    let said = error(&s);
    assert!(said.contains("library `x`") && said.contains("exclude") && said.contains("all of its sources"), "{said}");
}
