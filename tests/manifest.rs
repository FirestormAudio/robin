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

/// What loading a workspace whose root also says `root` complains about, if `a/robin.toml` says `text`.
fn complaint(root: &str, text: &str) -> String {
    let dir = workspace(&[("a/robin.toml", text), ("a/a.cpp", ""), ("a/a.h", ""), ("a/b.h", "")]);
    write(dir.path(), "robin.toml", &format!("{root}\n{ROOT}"));
    error(&dir)
}

#[test]
fn settings_without_effect_are_errors() {
    for (text, setting, owners) in [
        ("[executable.a]\npublic.defines = [\"A\"]", "public.defines", "libraries and cargo targets"),
        ("[plugin.a]\npublic.include_dirs = [\".\"]", "public.include_dirs", "libraries and cargo targets"),
        ("[link_list.a]\nprivate_deps = [\"b\"]", "private_deps", "libraries, executables and plugins"),
        ("[link_list.a]\ncompile_deps = [\"b\"]", "compile_deps", "libraries, executables and plugins"),
        ("[cargo.a]\ncompile_deps = [\"b\"]", "compile_deps", "libraries, executables and plugins"),
    ] {
        let said = complaint("", text);
        assert!(said.contains(&format!("`{setting}` is for {owners}")), "{text}: {said}");
    }
}

#[test]
fn presets_only_bring_what_their_users_can_have() {
    let root = "[preset.rust]\nfeatures = [\"fast\"]\n[preset.outer]\nuse = [\"rust\"]\n";
    for preset in ["rust", "outer"] {
        let said = complaint(root, &format!("[library.a]\nuse = [\"{preset}\"]\nsources = [\"a.cpp\"]\n"));
        assert!(said.contains("a/robin.toml: library `a`: preset `rust`: `features` is for cargo targets"), "{said}");
    }
    // So can a `when` in one.
    let root = "[preset.p.when.host]\nunity = 4\n";
    let said = complaint(root, "[link_list.a]\nuse = [\"p\"]\n");
    assert!(said.contains("preset `p`: `unity` is for"), "{said}");
}

#[test]
fn a_pattern_that_only_finds_headers_is_an_error() {
    for pattern in ["a.h", "*.h"] {
        let said = complaint("", &format!("[library.a]\nsources = [\"a.cpp\", \"{pattern}\"]\n"));
        assert!(said.contains("library `a`") && said.contains(&format!("`{pattern}`")), "{said}");
        assert!(said.contains("header"), "{said}");
    }
    let dir = workspace(&[("a/robin.toml", "[library.a]\nsources = [\"*\"]\n"), ("a/a.cpp", ""), ("a/a.h", "")]);
    load(dir.path()).unwrap();
}

#[test]
fn a_toolchain_folder_is_one_of_a_list() {
    let load_it = |root: &str| {
        let dir = workspace(&[]);
        write(dir.path(), "robin.toml", &format!("[toolchain.u]\nroot = {root}\n{ROOT}"));
        load(dir.path()).map(drop).map_err(|e| e.to_string())
    };
    for good in ["\"/usr\"", "\"$A\"", "[\"$A/b c/d\", \"$_B2\", \"e\"]"] {
        load_it(good).unwrap();
    }
    for (bad, why) in [
        ("[]", "there has to be a folder"),
        ("[\"a\", \"$B\"]", "`$B` is never used, since `a` before it needs no variable"),
        ("\"\"", "a folder's name is empty"),
        ("\"$\"", "`$` needs a variable's name after it"),
        ("\"${A}/b\"", "`$` needs a variable's name after it"),
        ("\"$A-b\"", "`$` needs a variable's name after it"),
        ("\"a/$B\"", "a variable can only come first"),
        ("\"$A/$B\"", "a variable can only come first"),
        ("3", "expected a folder or a list of folders"),
    ] {
        let said = load_it(bad).unwrap_err();
        assert!(said.contains(why) && said.contains("robin.toml:2"), "{bad}: {said}");
    }
}

#[test]
fn a_compiler_that_is_neither_clang_nor_gcc_is_an_error() {
    let load_it = |compiler: &str| {
        let dir = workspace(&[]);
        let text = format!("[toolchain.u]\nroot = \"/usr\"\ncompiler = {compiler}\n{ROOT}");
        write(dir.path(), "robin.toml", &text);
        load(dir.path()).map(drop).map_err(|e| e.to_string())
    };
    for good in ["\"clang++\"", "\"g++\"", "\"arm-none-eabi-g++\""] {
        load_it(good).unwrap();
    }
    for bad in ["\"clang++-23\"", "\"cl\"", "\"\"", "\"bin/g++\""] {
        let said = load_it(bad).unwrap_err();
        assert!(said.starts_with("robin.toml: toolchain `u`: ") && said.contains("compiler"), "{bad}: {said}");
    }
}

#[test]
fn names_in_braces_mean_one_thing() {
    let option = |name: &str| format!("[option.{name}]\nvalues = [\"x\"]\ndefault = \"x\"\n");
    for name in ["out", "root", "clang", "cxx", "flags"] {
        let said = complaint(&option(name), "");
        assert!(said.contains(&format!("`{name}`")) && said.contains("Robin's own"), "{said}");
    }
    let tool = "[tool.x]\nfind = [\"x\"]\n";
    let links = "[toolchain.u]\nroot = \"/usr\"\nlinks = { x = \"lib\" }\n";
    let command = "[command.x]\nrun = [\"true\"]\noutputs = [\"o\"]\n";
    let program = "[executable.x]\nsources = [\"a.cpp\"]\n";
    for (root, text) in [
        (format!("{}{tool}", option("x")), ""),
        (format!("{}{links}", option("x")), ""),
        (format!("{links}{tool}"), ""),
        (option("x"), command),
        (tool.into(), command),
        (option("x"), program),
        (links.into(), program),
    ] {
        let said = complaint(&root, text);
        assert!(said.contains("`{x}` would be ambiguous"), "{root}{text}: {said}");
    }
    // A library has no place in braces.
    let dir = workspace(&[("a/robin.toml", "[library.x]\nsources = [\"a.cpp\"]\n"), ("a/a.cpp", "")]);
    write(dir.path(), "robin.toml", &format!("{}{ROOT}", option("x")));
    load(dir.path()).unwrap();
}

#[test]
fn what_belongs_in_the_root_says_so() {
    for text in ["[platform.x]\ntoolchain = \"t\"\n", "rules = [\"x.star\"]\n", "min_robin = \"0.1\"\n"] {
        let said = complaint("", text);
        assert!(said.starts_with("a/robin.toml:1: ") && said.contains("only the robin.toml in the root"), "{said}");
    }
}

#[test]
fn a_newer_robin_can_be_asked_for() {
    let own = env!("CARGO_PKG_VERSION");
    for enough in ["0.1", "0.0.9", own] {
        let dir = workspace(&[]);
        write(dir.path(), "robin.toml", &format!("min_robin = \"{enough}\"\n{ROOT}"));
        load(dir.path()).unwrap();
    }
    // Before it stumbles over what it does not know.
    let said = complaint("nonsense = 1\nmin_robin = \"99.1\"\n", "");
    assert!(said.contains("needs Robin 99.1 or newer") && said.contains(own), "{said}");
    for wrong in ["\"new\"", "\"\"", "\"1.2.3.4\"", "1"] {
        let said = complaint(&format!("min_robin = {wrong}\n"), "");
        assert!(said.contains("robin.toml") && said.contains("`min_robin` is a version such as \"0.1\""), "{said}");
    }
}

#[test]
fn options_say_what_is_wrong_with_them() {
    for (option, wanted) in [
        ("values = [\"a\"]\ndefault = [\"a\"]", "one of its `values`"),
        ("default = 1", "a string or a list of strings"),
        ("default = \"{x}\"", "braces"),
        ("default = [\"a;b\"]", "`a;b`"),
        ("default = [\"a,b\"]", "`a,b`"),
        ("default = [\"\"]", "empty"),
    ] {
        let said = complaint(&format!("[option.x]\n{option}\n"), "");
        assert!(said.contains(wanted), "{option}: {said}");
    }
    let free = "[option.text]\ndefault = \"\"\n[option.list]\ndefault = []\n";
    let build = |options: &str| {
        complaint(
            &format!("{free}[build.b]\nplatform = \"host\"\nprofile = \"debug\"\noptions = {{ {options} }}\n"),
            "",
        )
    };
    for (options, wanted) in [
        ("text = [\"a\"]", "option `text` takes a text"),
        ("list = \"a\"", "option `list` takes a list"),
        ("sink = [\"host\"]", "option `sink` takes one of its `values`"),
    ] {
        let said = build(options);
        assert!(said.contains("build `b`") && said.contains(wanted), "{said}");
    }
    for option in ["text", "list"] {
        let said = complaint(free, &format!("[library.a]\nwhen.{option}.on.flags = [\"-x\"]\n"));
        assert!(said.contains(&format!("only `when.{option}.set`")), "{said}");
    }
}

#[test]
fn profiles_and_platforms_only_take_flags_from_presets() {
    for owner in ["[profile.p]\n", "[platform.p]\ntoolchain = \"t\"\n"] {
        let what = if owner.contains("profile") { "profile `p`" } else { "platform `p`" };
        let said = complaint(&format!("{owner}use = [\"none\"]\n"), "");
        assert!(said.contains(what) && said.contains("there is no preset `none`"), "{said}");
        let said = complaint(&format!("[preset.q]\ndeps = [\"a\"]\n{owner}use = [\"q\"]\n"), "[library.a]\n");
        assert!(said.contains(what) && said.contains("preset `q`") && said.contains("`deps`"), "{said}");
    }
}
