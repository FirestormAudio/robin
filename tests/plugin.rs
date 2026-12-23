//! Modules that a program loads while it runs.
#![cfg_attr(windows, allow(dead_code, unused_imports))]
mod common;
use common::{Space, stderr};
use serde_json::Value;
use std::process::{Command, Output};

const HOST: &str = r#"#include <cstdio>
#include <dlfcn.h>
int main(int, char** argv) {
	void* plugin = dlopen(argv[1], RTLD_NOW);
	if (plugin == nullptr) {
		std::puts(dlerror());
		return 1;
	}
	auto* answer = reinterpret_cast<int (*)()>(dlsym(plugin, "answer"));
	return answer != nullptr && answer() == 42 ? 0 : 2;
}
"#;

/// `effect` has a library in it, and `host` loads it.
fn space() -> Space {
    let s = Space::small();
    s.edit("robin.toml", "\"-Wall\"", "\"-Wall\", \"-fPIC\"");
    s.put("fx/robin.toml", "[library.inner]\nsources = [\"inner.cpp\"]\n[plugin.effect]\nfile = \"effect.clap\"\nsources = [\"effect.cpp\"]\ndeps = [\"inner\"]\n");
    s.put("fx/inner.cpp", "int shared = 21;\nint inner() { return shared; }\n");
    s.put("fx/effect.cpp", "int inner();\nextern \"C\" int answer() { return 2 * inner(); }\n");
    let host = "[executable.host]\nsources = [\"host.cpp\"]\n[test.loads]\nrun = \"host\"\nargs = [\"{effect}\"]\n";
    s.put("host/robin.toml", host);
    s.put("host/host.cpp", HOST);
    s
}

fn test(s: &Space) -> Output {
    Command::new(env!("CARGO_BIN_EXE_robin"))
        .args(["test", "debug", "-C"])
        .arg(&s.root)
        .env("ROBIN_CACHE", &s.cache)
        .output()
        .unwrap()
}

fn refused(s: &Space, what: &str) {
    let out = s.try_build(&["debug"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains(what), "{}", stderr(&out));
}

#[cfg(not(windows))]
#[test]
fn a_program_loads_it() {
    let s = space();
    let out = test(&s);
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
    assert!(s.root.join(".robin/out/debug/effect.clap").is_file());
    // A library in it is linked in again.
    s.edit("fx/inner.cpp", "21", "20");
    assert_eq!(test(&s).status.code(), Some(1));
    s.edit("fx/inner.cpp", "20", "21");
    assert_eq!(s.build(&["debug:effect"]).list(), Vec::<String>::new());
}

#[cfg(not(windows))]
#[test]
fn the_file_can_get_another_name() {
    let s = space();
    s.build(&["debug"]);
    s.edit("fx/robin.toml", "file = \"effect.clap\"\n", "");
    s.build(&["debug"]);
    assert!(s.root.join(".robin/out/debug/effect.so").is_file());
    assert!(!s.root.join(".robin/out/debug/effect.clap").exists());
}

/// Apple's compiler makes no other code.
#[cfg(target_os = "linux")]
#[test]
fn code_for_a_fixed_place_is_refused() {
    let s = space();
    s.edit("robin.toml", "\"-fPIC\"", "\"-fno-pic\"");
    let out = s.try_build(&["debug:effect"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("a plugin can be loaded anywhere") && said.contains("`-fPIC`"), "{said}");
}

#[cfg(not(windows))]
#[test]
fn a_query_describes_it() {
    let s = space();
    let out = Command::new(env!("CARGO_BIN_EXE_robin"))
        .args(["query", "debug", "effect", "-C"])
        .arg(&s.root)
        .env("ROBIN_CACHE", &s.cache)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let about: Value = serde_json::from_slice(&out.stdout).unwrap();
    let effect = &about["targets"]["effect"];
    assert_eq!(effect["kind"], "plugin");
    assert_eq!(effect["outputs"], serde_json::json!([".robin/out/debug/effect.clap"]));
    assert_eq!(effect["links"], serde_json::json!(["inner"]));
}

#[test]
fn mistakes_are_named() {
    let with = |from: &str, to: &str| {
        let s = space();
        s.edit("fx/robin.toml", from, to);
        s
    };
    refused(&with("\"effect.clap\"", "\"../effect.clap\""), "`file` is a name, not a path");
    refused(&with("\"effect.clap\"", "\"\""), "`file` is a name, not a path");
    refused(&with("\"effect.clap\"", "\"libinner.a\""), "`libinner.a` is the output of plugin `effect` too");
    refused(&with("[library.inner]", "[library.inner]\nfile = \"x\""), "`file` means nothing here");
    refused(&with("deps = [\"inner\"]", "when.dev.file = \"x\""), "`file` cannot appear inside `when`");
    let s = space();
    s.edit("robin.toml", "[profile.dev]", "[preset.p]\nfile = \"x\"\n[profile.dev]");
    refused(&s, "`file` is for plugins");
    let s = space();
    s.edit("host/robin.toml", "sources", "deps = [\"effect\"]\nsources");
    refused(&s, "`effect` is a plugin, which nothing can depend on");
}

#[cfg(windows)]
#[test]
fn windows_cannot_link_it() {
    for request in ["debug:effect", "debug"] {
        let out = space().try_build(&[request]);
        assert_eq!(out.status.code(), Some(2), "{request}: {}", stderr(&out));
        assert!(stderr(&out).contains("Robin cannot link plugins on Windows"), "{}", stderr(&out));
    }
}
