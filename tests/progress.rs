//! What a terminal shows during a build.
#![cfg(unix)]
mod common;
use common::Space;
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;

/// The fixture with a command that takes a while.
fn slow() -> Space {
    let s = Space::small();
    let command = "\n[command.nap]\nrun = [\"/bin/sh\", \"-c\", \"sleep 1; echo woke >&2; echo > $0/nap.h\", \"{out}\"]\noutputs = [\"nap.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + command));
    s.edit("app/robin.toml", "deps =", "include_dirs = [\"{nap}\"]\ndeps =");
    s
}

/// What a build says to a terminal.
fn on_terminal(s: &Space, args: &[&str]) -> String {
    let (mut ours, mut theirs) = (0, 0);
    let none = std::ptr::null_mut();
    // SAFETY: it gets two places for the descriptors, and may do without the rest.
    assert_eq!(unsafe { libc::openpty(&mut ours, &mut theirs, none, none.cast(), none.cast()) }, 0);
    // SAFETY: both were just opened, and nothing else has them.
    let (mut ours, theirs) = unsafe { (File::from_raw_fd(ours), File::from_raw_fd(theirs)) };
    let mut command = s.command(args);
    let mut child = command.env("TERM", "xterm").stderr(theirs).spawn().unwrap();
    // It holds the other end too.
    drop(command);
    let (mut said, mut part) = (Vec::new(), [0; 4096]);
    // On Linux, the end is an error.
    while let Ok(count @ 1..) = ours.read(&mut part) {
        said.extend_from_slice(&part[..count]);
    }
    assert!(child.wait().unwrap().success());
    String::from_utf8(said).unwrap()
}

const CLEAR: &str = "\r\x1b[K";

#[test]
fn a_terminal_shows_what_is_being_done() {
    let said = on_terminal(&slow(), &["debug"]);
    assert!(said.contains("command nap"), "{said:?}");
    // Messages have lines of their own, and the last one is not left with anything beside it.
    assert!(said.contains(&format!("{CLEAR}command nap:\r\nwoke\r\n")), "{said:?}");
    let end = said.rsplit(CLEAR).next().unwrap();
    assert!(end.starts_with("built ") && end.ends_with("actions run\r\n"), "{said:?}");
}

#[test]
fn nothing_else_shows_it() {
    let s = slow();
    let out = s.try_build(&["debug"]);
    assert!(!out.stderr.contains(&b'\x1b') && !out.stderr.contains(&b'\r'));
    assert!(!on_terminal(&s, &["debug", "-v"]).contains('\x1b'));
}
