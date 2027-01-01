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

#[test]
fn fix_adds_what_is_missing() {
    let s = space();
    s.put("lc/robin.toml", "# Both.\n[library.c]\nsources = [\"*.cpp\"] # all\n");
    let said = says(&s, &["--fix"], 0);
    for name in ["a", "b"] {
        assert!(said.contains(&format!("lc/robin.toml: library `c` now lists `{name}`\n")), "{said}");
    }
    assert!(!said.contains("error"), "{said}");
    let text = s.read("lc/robin.toml");
    assert_eq!(text, "# Both.\n[library.c]\nsources = [\"*.cpp\"] # all\ndeps = [\"a\", \"b\"]\n");
    s.build(&["debug:c"]);
}

#[test]
fn fix_finds_what_was_hidden() {
    let s = space();
    s.put("lc/d.cpp", "int d() { return 1; }\n");
    s.put("la/a.cppm", "export module a;\nimport b;\nexport int a() { return b(); }\n");
    says(&s, &["--fix"], 0);
    assert_eq!(s.read("la/robin.toml"), "[library.a]\nsources = [\"a.cppm\"]\ndeps = [\"b\"]\n");
    s.build(&["debug:c"]);
}

/// A rule `pair` that makes a library called `<name>_made`.
fn rule(attributes: &str, deps: &str) -> Space {
    let s = space();
    std::fs::remove_dir_all(s.root.join("lc")).unwrap();
    s.put("robin.toml", &format!("rules = [\"pair.star\"]\n{}", s.read("robin.toml")));
    s.put(
        "pair.star",
        &format!(
            "def _pair(ctx):\n    ctx.library(ctx.name + \"_made\", sources = ctx.attrs.sources{deps})\n\n\
             pair = rule(implementation = _pair, attrs = {{\"sources\": attr.sources(){attributes}}})\n"
        ),
    );
    s.put("use/robin.toml", "[pair.both]\nsources = [\"*.cpp\"]\n");
    s.put("use/use.cpp", "import a;\nint use() { return a(); }\n");
    s
}

#[test]
fn fix_goes_to_the_table_of_a_rule() {
    let s = rule(", \"deps\": attr.targets(default = [])", ", deps = ctx.attrs.deps");
    says(&s, &["--fix"], 0);
    assert_eq!(s.read("use/robin.toml"), "[pair.both]\nsources = [\"*.cpp\"]\ndeps = [\"a\"]\n");
    s.build(&["debug:both_made"]);
}

#[test]
fn fix_leaves_what_it_cannot_mend() {
    let s = rule("", "");
    let before = s.read("use/robin.toml");
    let said = says(&s, &["--fix"], 1);
    assert!(said.contains("error: use/use.cpp imports `a`"), "{said}");
    assert!(said.contains("\n  it cannot be added: ") && said.contains("there is no attribute `deps`"), "{said}");
    assert_eq!(s.read("use/robin.toml"), before);

    // `a` needs `c`, which would then need `a`.
    let s = space();
    s.put("la/robin.toml", "[library.a]\nsources = [\"a.cppm\"]\ndeps = [\"c\"]\n");
    let said = says(&s, &["--fix"], 1);
    assert!(said.contains(&format!("error: {A} (builds debug, release)\n  it cannot be added: ")), "{said}");
    assert_eq!(s.read("lc/robin.toml"), "[library.c]\nsources = [\"*.cpp\"]\ndeps = [\"b\"]\n");
}

#[test]
fn fix_goes_on_if_another_build_is_wrong() {
    let s = space();
    s.put("lv/robin.toml", "[library.v]\nvariant_of = \"a\"\nflags = [\"-DV\"]\n");
    s.put("lw/robin.toml", "[library.w]\nonly = [\"release\"]\nsources = [\"w.cpp\"]\ndeps = [\"a\", \"v\"]\n");
    s.put("lw/w.cpp", "int w() { return 1; }\n");
    let said = says(&s, &["release"], 1);
    assert!(said.contains("it lists both `a` and its variant `v`"), "{said}");
    says(&s, &["--fix", "debug"], 0);
    s.build(&["debug:c"]);
}

#[test]
fn fix_says_if_a_rule_keeps_the_entry_to_itself() {
    let s = rule(", \"deps\": attr.targets(default = [])", "");
    let before = s.read("use/robin.toml");
    for _ in 0..2 {
        let said = says(&s, &["--fix"], 1);
        assert!(
            said.contains(
                "\n  it cannot be added: use/robin.toml: pair `both` does not pass its `deps` on to `both_made`"
            ),
            "{said}"
        );
        assert!(!said.contains("now lists"), "{said}");
        assert_eq!(s.read("use/robin.toml"), before);
    }
}

#[test]
fn fix_keeps_what_a_rule_lists_by_default() {
    let s = rule(", \"deps\": attr.targets(default = [\"b\"])", ", deps = ctx.attrs.deps");
    s.put("use/more.cpp", "import b;\nint more() { return b(); }\n");
    says(&s, &["--fix"], 0);
    assert_eq!(s.read("use/robin.toml"), "[pair.both]\nsources = [\"*.cpp\"]\ndeps = [\"b\", \"a\"]\n");
    s.build(&["debug:both_made"]);
}

/// A run may be stopped at any moment, so what is only tried is never in the file.
#[cfg(unix)]
#[test]
fn fix_writes_only_what_is_right() {
    use std::os::unix::fs::MetadataExt;
    let s = space();
    s.put("la/robin.toml", "[library.a]\nsources = [\"a.cppm\"]\ndeps = [\"c\"]\n");
    s.put("lc/robin.toml", "[library.c]\nsources = [\"*.cpp\"]\ndeps = [\"b\"]\n");
    let file = || s.root.join("lc/robin.toml").metadata().unwrap().ino();
    let before = file();
    says(&s, &["--fix"], 1);
    assert_eq!(file(), before);
}

#[cfg(unix)]
#[test]
fn fix_follows_no_link_to_what_robin_made() {
    let s = space();
    s.put(".robin/x/r.toml", &s.read("lc/robin.toml"));
    std::fs::remove_file(s.root.join("lc/robin.toml")).unwrap();
    std::os::unix::fs::symlink("../.robin/x/r.toml", s.root.join("lc/robin.toml")).unwrap();
    let said = says(&s, &["--fix"], 1);
    assert!(said.contains("is not the workspace's own"), "{said}");
    assert!(!s.read(".robin/x/r.toml").contains("deps"));
}

#[test]
fn a_wrong_option_is_a_mistake_in_the_request() {
    let s = space();
    let said = says(&s, &["--option", "nope=1"], 2);
    assert!(said.contains("there is no option `nope`") && !said.contains("checked"), "{said}");
}

#[cfg(unix)]
#[test]
fn fix_writes_through_a_link() {
    let s = space();
    s.put("lc/real.toml", &s.read("lc/robin.toml"));
    std::fs::remove_file(s.root.join("lc/robin.toml")).unwrap();
    std::os::unix::fs::symlink("real.toml", s.root.join("lc/robin.toml")).unwrap();
    says(&s, &["--fix"], 0);
    assert!(s.root.join("lc/robin.toml").is_symlink());
    assert!(s.read("lc/real.toml").contains("\"a\", \"b\""));
}

#[cfg(unix)]
#[test]
fn fix_keeps_the_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let s = space();
    let file = s.root.join("lc/robin.toml");
    let set = |mode| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    set(0o444);
    let before = s.read("lc/robin.toml");
    let said = says(&s, &["--fix"], 1);
    assert!(said.contains("\n  it cannot be added: lc/robin.toml is read-only\n"), "{said}");
    assert_eq!(s.read("lc/robin.toml"), before);
    set(0o640);
    says(&s, &["--fix"], 0);
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o640);
}

#[test]
fn a_build_named_twice_is_checked_once() {
    let said = says(&space(), &["debug", "debug"], 1);
    assert!(
        said.contains(&format!("error: {A} (build debug)\n")) && last(&said).starts_with("checked 1 build "),
        "{said}"
    );
}

#[cfg(unix)]
#[test]
fn a_command_that_fails_runs_once() {
    let s = space();
    s.put("robin.toml", &format!("{}\n[tool.sh]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    s.put(
        "lg/robin.toml",
        "[command.g]\nrun = [\"{sh}\", \"lg/g.sh\"]\ninputs = [\"g.sh\"]\noutputs = [\"g.cpp\"]\n\n\
         [library.h]\nsources = [\"{g}/g.cpp\"]\n",
    );
    let count = s.cache.join("count");
    s.put("lg/g.sh", &format!("echo ran >> {}\nexit 1\n", count.display()));
    let said = says(&s, &[], 1);
    assert_eq!(said.matches("(builds debug, release)").count(), 3, "{said}");
    assert_eq!(std::fs::read_to_string(count).unwrap(), "ran\n");
}
