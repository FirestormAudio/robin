//! Profiles that build with a sanitizer. Its programs only run where they were built for.
#![cfg(unix)]
mod common;
use common::{Space, stderr};
use std::process::Output;

const MANIFEST: &str = r#"
[toolchain.host]
TOOLCHAIN
sysroot = "xcrun"

[toolchain.host.std]
manifest = "auto"

[platform.host]
toolchain = "host"
cxx_flags = ["-std=c++23"]

[profile.normal]

[profile.ub]
sanitize = ["undefined"]
IGNORE
flags = ["-fno-sanitize-recover=all"]

[profile.all-ub]
sanitize = ["undefined"]
sanitize_all = true

[profile.asan]
sanitize = ["address"]

[build.plain]
platform = "host"
profile = "normal"

[build.checked]
platform = "host"
profile = "ub"

[build.everything]
platform = "host"
profile = "all-ub"

[build.memory]
platform = "host"
profile = "asan"

[fetch.dep]
manifest = "dep.toml"
git = "DEP"
commit = "COMMIT"

[library.sum]
sources = ["sum.cpp"]

[executable.app]
sources = ["app.cpp"]
deps = ["sum", "dep"]

[test.adds]
run = "app"
args = ["1"]

[test.overflows]
run = "app"
args = ["2147483647"]
"#;

/// A program that overflows if its argument is large, with a fetched module.
fn space() -> Space {
    let s = Space::empty();
    let dep = s.dir.path().join("dep.git");
    std::fs::create_dir(&dep).unwrap();
    std::fs::write(dep.join("dep.cppm"), "export module dep;\nimport std;\nexport int dep(int x);\n").unwrap();
    std::fs::write(dep.join("dep.cpp"), "module dep;\nint dep(int x) { return x; }\n").unwrap();
    let git = |args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(&dep);
        let out = command.env("GIT_CONFIG_GLOBAL", dep.join("none")).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    let manifest = MANIFEST.replace("TOOLCHAIN", &common::toolchain()).replace("DEP", &dep.display().to_string());
    // GCC has no such lists. This one is empty but in the test that is about them.
    let ignore = if common::gcc() { "" } else { "sanitize_ignore = \"ignore.txt\"\n" };
    let manifest = manifest.replace("IGNORE\n", ignore);
    s.put("robin.toml", &manifest.replace("COMMIT", &git(&["rev-parse", "HEAD"])));
    s.put("dep.toml", "[library.dep]\nsources = [\"dep.cppm\", \"dep.cpp\"]\n");
    s.put("ignore.txt", "# nothing yet\n");
    s.put("sum.cpp", "int sum(int a, int b) { return a + b; }\n");
    s.put(
        "app.cpp",
        "import std;\nimport dep;\nint sum(int, int);\nint main(int, char** argv) {\n\
         \tstd::println(\"{}\", sum(dep(std::atoi(argv[1])), 1));\n}\n",
    );
    s
}

fn test(s: &Space, args: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["test", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache);
    command.output().unwrap()
}

/// The command that compiles `source`, from a build that says all it runs.
fn compile<'a>(said: &'a str, source: &str) -> &'a str {
    let compiles = |line: &&str| line.contains(" -c ") && line.contains(source);
    said.lines().find(compiles).unwrap_or_else(|| panic!("nothing compiles {source}:\n{said}"))
}

#[test]
fn a_fault_fails_the_test() {
    let s = space();
    let plain = test(&s, &["plain"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    let checked = test(&s, &["checked"]);
    let said = format!("{}{}", String::from_utf8_lossy(&checked.stdout), stderr(&checked));
    assert!(!checked.status.success(), "{said}");
    assert!(said.contains("sum.cpp:1:") && said.contains("signed integer overflow"), "{said}");
    assert!(test(&s, &["checked", "adds"]).status.success(), "the other test is fine");
}

#[test]
fn fetched_code_and_std_are_left_out_unless_the_profile_says_all() {
    let s = space();
    let said = stderr(&s.try_build(&["checked", "-v"]));
    assert!(compile(&said, "sum.cpp").contains("-fsanitize=undefined"), "{said}");
    assert!(!compile(&said, "dep.cpp ").contains("-fsanitize"), "{said}");
    // The importer's flags come first, so that a profile's own can take some checks out again.
    let flags = compile(&said, "sum.cpp");
    assert!(flags.find("-fsanitize=undefined") < flags.find("-fno-sanitize-recover=all"), "{flags}");
    let said = stderr(&s.try_build(&["everything", "-v"]));
    let compiles: Vec<&str> = said.lines().filter(|l| l.contains(" -c ")).collect();
    assert!(compiles.len() > 4, "{said}");
    let without: Vec<&&str> = compiles.iter().filter(|l| !l.contains("-fsanitize=undefined")).collect();
    assert!(without.is_empty(), "{without:?}");
}

#[test]
fn changing_the_ignore_list_rebuilds() {
    if common::only_clang("GCC has no `sanitize_ignore`") {
        return;
    }
    let s = space();
    assert!(!test(&s, &["checked"]).status.success());
    s.put("ignore.txt", "[signed-integer-overflow]\nfun:*sum*\n");
    let out = test(&s, &["checked"]);
    assert!(out.status.success(), "{}", stderr(&out));
    s.put("ignore.txt", "# nothing again\n");
    assert!(!test(&s, &["checked"]).status.success());
}

#[test]
fn a_module_of_uninstrumented_code_works_with_address_checks() {
    let s = space();
    let out = test(&s, &["memory"]);
    assert!(out.status.success(), "{}", stderr(&out));
    s.put("sum.cpp", "int sum(int a, int b) { int* p = new int(a); delete p; return *p + b; }\n");
    let out = test(&s, &["memory", "adds"]);
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
    assert!(!out.status.success() && said.contains("heap-use-after-free"), "{said}");
}

#[test]
fn builds_with_and_without_stay_apart() {
    let s = space();
    s.build(&["plain"]);
    let plain = s.outputs();
    s.build(&["checked"]);
    for (path, bytes) in &plain {
        assert!(s.outputs()[path] == *bytes, "{path} changed");
    }
    assert_eq!(s.build(&["plain"]).list(), [""; 0]);
    assert_eq!(s.build(&["checked"]).list(), [""; 0]);
}

#[test]
fn settings_without_a_sanitizer_are_refused() {
    let s = space();
    s.edit("robin.toml", "[profile.normal]\n", "[profile.normal]\nsanitize_all = true\n");
    let said = stderr(&s.try_build(&["plain"]));
    assert!(said.contains("profile `normal`: `sanitize_all` needs `sanitize`"), "{said}");
}
