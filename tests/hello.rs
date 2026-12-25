//! Builds and tests the example that the README sends people to.
mod common;
use common::{Space, copy, stderr};
use std::path::Path;

#[test]
fn the_example_builds_and_passes() {
    // Robin only cross-compiles there, and the example is for the computer itself.
    if cfg!(windows) || std::env::var_os("ROBIN_TEST_SMALL_STD").is_some() {
        return;
    }
    let s = Space::empty();
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hello"), &s.root);
    if common::gcc() {
        s.edit("robin.toml", "root = [\"$HELLO_LLVM\", \"/usr\"]", &common::toolchain());
    }
    let run = |args: &[&str]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
        command.args(args).arg("-C").arg(&s.root).env("ROBIN_CACHE", &s.cache);
        if let Some(llvm) = std::env::var_os("ROBIN_TEST_LLVM") {
            command.env("HELLO_LLVM", llvm);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
    };
    run(&["test", "debug", "--option", "greeting=Goodbye"]);
    run(&["test", "release"]);
    run(&["build", "release"]);
    let program = std::process::Command::new(s.root.join(".robin/out/release/hello")).arg("Robin").output().unwrap();
    assert_eq!(String::from_utf8(program.stdout).unwrap(), "Hello, Robin!\n");
}
