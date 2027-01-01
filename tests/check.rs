//! `robin check`.
mod common;
use common::{Space, stderr};
use std::process::{Command, Output};

/// `a` and `b` have a module each, and `c` imports both without listing them.
fn space() -> Space {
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
    s.put("lc/robin.toml", "[library.c]\nsources = [\"*.cpp\"]\n");
    s
}

const A: &str =
    "lc/c.cpp imports `a` from library `a`, which library `c` does not list; add it in lc/robin.toml: deps = [\"a\"]";
const B: &str =
    "lc/d.cpp imports `b` from library `b`, which library `c` does not list; add it in lc/robin.toml: deps = [\"b\"]";

fn check(s: &Space, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["check", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache).output().unwrap()
}

/// What it says, if it ends with `code`.
fn says(s: &Space, args: &[&str], code: i32) -> String {
    let out = check(s, args);
    assert_eq!(out.status.code(), Some(code), "{}", stderr(&out));
    stderr(&out)
}

fn add_build(s: &Space, text: &str) {
    s.put("robin.toml", &format!("{}\n{text}", s.read("robin.toml")));
}

fn last(said: &str) -> &str {
    said.lines().last().unwrap_or_default()
}

#[test]
fn finds_problems_in_every_build() {
    let s = space();
    let said = says(&s, &[], 1);
    for text in [A, B] {
        let line = format!("error: {text} (builds debug, release)");
        assert_eq!(said.lines().filter(|l| *l == line).count(), 1, "{said}");
    }
    assert!(last(&said).starts_with("checked 2 builds in ") && last(&said).ends_with(": 2 errors"), "{said}");
    assert!(!s.root.join(".robin/out").exists());
    let said = says(&s, &["release"], 1);
    assert!(said.contains(&format!("{A} (build release)")) && !said.contains("debug"), "{said}");
}

#[test]
fn compiles_nothing() {
    let s = Space::small();
    s.put("bad/robin.toml", "[library.bad]\nsources = [\"bad.cpp\"]\n");
    s.put("bad/bad.cpp", "int bad = \"text\";\n");
    let said = says(&s, &[], 0);
    assert!(last(&said).starts_with("checked 2 builds in ") && !said.contains("error"), "{said}");
}

#[test]
fn goes_on_past_a_build_it_cannot_plan() {
    let s = space();
    add_build(
        &s,
        "[toolchain.none]\nroot = \"/nowhere\"\n\n[platform.none]\ntoolchain = \"none\"\n\n\
         [build.broken]\nplatform = \"none\"\nprofile = \"dev\"\n",
    );
    let said = says(&s, &[], 1);
    for text in [A, B] {
        assert!(said.contains(&format!("error: {text} (builds debug, release)")), "{said}");
    }
    assert!(said.contains("(build broken)"), "{said}");
    assert!(last(&said).starts_with("checked 3 builds in ") && last(&said).ends_with(": 3 errors"), "{said}");
}

#[test]
fn passes_over_builds_for_other_systems() {
    let s = Space::small();
    let other = if cfg!(target_os = "macos") { "linux" } else { "macos" };
    add_build(&s, &format!("[build.elsewhere]\nplatform = \"host\"\nprofile = \"dev\"\nhosts = [\"{other}\"]\n"));
    let said = says(&s, &[], 0);
    assert!(said.contains(&format!("passed over `elsewhere`, which is for {other}")), "{said}");
    assert!(last(&said).starts_with("checked 2 builds in "), "{said}");
    let said = says(&s, &["elsewhere"], 0);
    assert!(last(&said).starts_with("checked 1 build in ") && !said.contains("passed over"), "{said}");
}

#[test]
fn refuses_what_there_is_not() {
    let s = Space::small();
    let said = says(&s, &["nothing"], 2);
    assert!(said.contains("there is no build `nothing` (there is debug, release)"), "{said}");
    add_build(&s, "[build.odd]\nplatform = \"host\"\nprofile = \"dev\"\nhosts = [\"beos\"]\n");
    let said = says(&s, &[], 2);
    assert!(said.contains("build `odd`: there is no system `beos` (there is linux, macos, windows)"), "{said}");
}
