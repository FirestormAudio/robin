use robin::manifest::{When, load};
use std::path::Path;

const ROOT: &str = r#"
[toolchain.t]
root = "/usr"
[platform.host]
toolchain = "t"
[platform.device]
toolchain = "t"
[profile.debug]
[option.sink]
values = ["host", "device"]
default = "host"
[build.dev]
platform = "host"
profile = "debug"
"#;

fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "robin.toml", ROOT);
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn error(dir: &tempfile::TempDir) -> String {
    match load(dir.path()) {
        Ok(_) => panic!("load succeeded"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn loads_nested_targets() {
    let dir = workspace(&[
        ("src/a/robin.toml", "[library.a]\nsources = [\"*.cpp\"]\ninclude_dirs = [\"..\", \"inc\"]\n"),
        ("src/a/x.cpp", ""),
        ("src/a/inc/x.h", ""),
    ]);
    let ws = load(dir.path()).unwrap();
    let a = &ws.libraries["a"];
    assert_eq!(a.dir, "src/a");
    assert_eq!(a.settings.sources, ["src/a/x.cpp"]);
    assert_eq!(a.settings.include_dirs, ["src", "src/a/inc"]);
}

#[test]
fn glob_stops_at_nested_manifest() {
    let dir = workspace(&[
        ("src/robin.toml", "[library.outer]\nsources = [\"**/*.cpp\"]\n"),
        ("src/top.cpp", ""),
        ("src/plain/y.cpp", ""),
        ("src/a/robin.toml", "[library.a]\nsources = [\"*.cpp\"]\n"),
        ("src/a/x.cpp", ""),
        ("src/a/deep/z.cpp", ""),
    ]);
    let ws = load(dir.path()).unwrap();
    assert_eq!(ws.libraries["outer"].settings.sources, ["src/plain/y.cpp", "src/top.cpp"]);
}

#[test]
fn unknown_key_names_file_line_and_key() {
    let dir = workspace(&[("src/a/robin.toml", "\n[library.a]\nsorces = [\"x.cpp\"]\n")]);
    let e = error(&dir);
    assert!(e.contains("src/a/robin.toml:3") && e.contains("sorces"), "{e}");
}

#[test]
fn unmatched_pattern_is_an_error() {
    let dir = workspace(&[("src/robin.toml", "[library.a]\nsources = [\"missing/*.cpp\"]\n")]);
    let e = error(&dir);
    assert!(e.contains("src/robin.toml") && e.contains("missing/*.cpp"), "{e}");
}

#[test]
fn file_settings_must_match_a_source() {
    let dir = workspace(&[
        ("robin.toml", &format!("{ROOT}[library.a]\nsources = [\"x.cpp\"]\nfiles.\"y.cpp\".flags = [\"-w\"]\n")),
        ("x.cpp", ""),
        ("y.cpp", ""),
    ]);
    let e = error(&dir);
    assert!(e.contains("y.cpp") && e.contains("library `a`"), "{e}");
}

#[test]
fn duplicate_target_names_both_files() {
    let lib = "[library.same]\nsources = [\"x.cpp\"]\n";
    let dir = workspace(&[("a/robin.toml", lib), ("a/x.cpp", ""), ("b/robin.toml", lib), ("b/x.cpp", "")]);
    let e = error(&dir);
    assert!(e.contains("a/robin.toml") && e.contains("b/robin.toml") && e.contains("same"), "{e}");
}

#[test]
fn unsupported_kinds_say_so() {
    let dir = workspace(&[("a/robin.toml", "[plugin.x]\nsources = [\"x.cpp\"]\n")]);
    let e = error(&dir);
    assert!(e.contains("`plugin` targets are not supported"), "{e}");
}

#[test]
fn when_takes_declared_names() {
    let lib =
        "[library.a]\nsources = [\"x.cpp\"]\nwhen.device.flags = [\"-marm\"]\nwhen.sink.host.sources = [\"h.cpp\"]\n";
    let dir = workspace(&[("a/robin.toml", lib), ("a/x.cpp", ""), ("a/h.cpp", "")]);
    let ws = load(dir.path()).unwrap();
    let when = &ws.libraries["a"].settings.when;
    assert!(when.iter().any(|(w, s)| *w == When::Name("device".into()) && s.flags == ["-marm"]));
    let host = When::Option { name: "sink".into(), value: "host".into() };
    assert!(when.iter().any(|(w, s)| *w == host && s.sources == ["a/h.cpp"]));
}

#[test]
fn when_on_unknown_name_is_an_error() {
    for (key, wanted) in [("nowhere", "nowhere"), ("sink.sideways", "sideways")] {
        let lib = format!("[library.a]\nsources = [\"x.cpp\"]\nwhen.{key}.flags = [\"-w\"]\n");
        let dir = workspace(&[("a/robin.toml", &lib), ("a/x.cpp", "")]);
        let e = error(&dir);
        assert!(e.contains("a/robin.toml") && e.contains(wanted), "{e}");
    }
}

#[test]
fn unknown_references_are_errors() {
    for (text, wanted) in [
        ("[build.x]\nplatform = \"moon\"\nprofile = \"debug\"\n", "moon"),
        ("[build.x]\nplatform = \"host\"\nprofile = \"debug\"\noptions = { sink = \"no\" }\n", "no"),
        ("[library.a]\nsources = [\"x.cpp\"]\ndeps = [\"ghost\"]\n", "ghost"),
        ("[library.a]\nsources = [\"x.cpp\"]\nuse = [\"polish\"]\n", "polish"),
        ("[profile.host]\n", "host"),
        ("[library.a]\nsources = [\"x.cpp\"]\ninclude_dirs = [\"../outside\"]\n", "../outside"),
    ] {
        let dir = workspace(&[("robin.toml", &format!("{ROOT}{text}")), ("x.cpp", "")]);
        let e = error(&dir);
        assert!(e.contains(wanted) && e.contains("robin.toml"), "{e}");
    }
}

#[test]
fn a_missing_include_folder_is_an_error() {
    for (setting, wrong) in [
        ("include_dirs = [\"inc\", \"icn\"]", true),
        ("public.system_include_dirs = [\"icn\"]", true),
        ("when.device.include_dirs = [\"icn\"]", true),
        ("include_dirs = [\"inc\", \"{made}/icn\"]", false),
    ] {
        let lib = format!("[library.a]\nsources = [\"x.cpp\"]\n{setting}\n");
        let dir = workspace(&[("a/robin.toml", &lib), ("a/x.cpp", ""), ("a/inc/x.h", "")]);
        if wrong {
            assert!(error(&dir).contains("a/robin.toml: library `a`: there is no folder `a/icn`"), "{}", error(&dir));
        } else {
            load(dir.path()).unwrap();
        }
    }
}
