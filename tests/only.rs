//! Targets and tests that exist in some builds only.
mod common;
use common::{Space, stderr};
use std::process::{Command, Output};

/// `odd` compiles in the build `release` only.
fn space(more: &str) -> Space {
    let s = Space::small();
    s.put("odd/robin.toml", &format!("[library.odd]\nonly = [\"release\"]\nsources = [\"odd.cpp\"]\n{more}"));
    s.put("odd/odd.cpp", "#ifndef NDEBUG\n#error not here\n#endif\nint odd() { return 1; }\n");
    let root = s.read("robin.toml");
    if !root.contains("NDEBUG") {
        s.edit("robin.toml", "[profile.release]", "[profile.release]\ndefines = [\"NDEBUG\"]");
    }
    s
}

fn error(out: &Output, code: i32) -> String {
    assert_eq!(out.status.code(), Some(code), "{}", stderr(out));
    stderr(out)
}

fn robin(s: &Space, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(args).arg("-C").arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap()
}

#[test]
fn a_build_leaves_out_what_is_for_others() {
    let s = space("");
    assert!(!s.build(&["debug"]).list().iter().any(|a| a.contains("odd")));
    assert!(s.build(&["release"]).list().contains(&"compile odd/odd.cpp".to_string()));
}

#[test]
fn asking_for_it_elsewhere_is_a_mistake() {
    let s = space("");
    let said = error(&s.try_build(&["debug:odd"]), 2);
    assert!(said.contains("`odd` is not in the build `debug`") && said.contains("release"), "{said}");
    let said = error(&robin(&s, &["query", "debug", "odd"]), 2);
    assert!(said.contains("`odd` is not in the build `debug`"), "{said}");
}

#[test]
fn what_is_there_cannot_need_what_is_not() {
    let s = space("[library.user]\nsources = [\"user.cpp\"]\ndeps = [\"odd\"]\n");
    s.put("odd/user.cpp", "int user;\n");
    let said = error(&s.try_build(&["debug"]), 2);
    assert!(said.contains("library `user`") && said.contains("`odd` is not in the build `debug`"), "{said}");
    s.build(&["release"]);
}

#[test]
fn names_that_are_nothing_are_a_mistake() {
    let s = space("");
    s.edit("odd/robin.toml", "only = [\"release\"]", "only = [\"relaese\"]");
    let said = error(&s.try_build(&["debug"]), 2);
    assert!(said.contains("library `odd`") && said.contains("`relaese` is not a platform, profile or build"), "{said}");
    s.edit("odd/robin.toml", "only = [\"relaese\"]", "when.debug.only = [\"release\"]");
    assert!(error(&s.try_build(&["debug"]), 2).contains("`only` cannot appear inside `when`"));
    let s = space("");
    s.put("robin.toml", &format!("{}\n[preset.some]\nonly = [\"debug\"]\n", s.read("robin.toml")));
    assert!(error(&s.try_build(&["debug"]), 2).contains("preset `some`: `only` is for targets and tests"));
}

#[test]
fn query_and_compdb_leave_it_out() {
    let s = space("");
    let out = robin(&s, &["query", "debug"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let all: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(all["targets"].get("odd").is_none() && all["targets"].get("text").is_some());
    let out = robin(&s, &["compdb", "debug"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!s.read("compile_commands.json").contains("odd.cpp"));
}

/// A test goes with its program, and can say more itself.
#[cfg(unix)]
#[test]
fn tests_go_with_their_programs() {
    let program = "[executable.tester]\nonly = [\"debug\"]\nsources = [\"main.cpp\"]\n";
    let tests = "[test.with_program]\nrun = \"tester\"\n[test.never]\nrun = \"tester\"\nonly = [\"release\"]\n[test.always]\nrun = \"shell\"\nargs = [\"-c\", \"true\"]\n";
    let s = space(&format!("{program}{tests}"));
    s.put("robin.toml", &format!("{}\n[tool.shell]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    s.put("odd/main.cpp", "int main() {}\n");
    let debug = robin(&s, &["test", "debug"]);
    assert!(debug.status.success() && stderr(&debug).contains("2 tests passed"), "{}", stderr(&debug));
    let release = robin(&s, &["test", "release"]);
    assert!(release.status.success() && stderr(&release).contains("1 test passed"), "{}", stderr(&release));
}
