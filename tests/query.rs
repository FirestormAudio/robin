//! What `robin query` prints.
mod common;
use common::{Space, files, stderr};
use serde_json::{Value, json};
use std::process::Output;

fn query(s: &Space, args: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["query", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache).output().unwrap()
}

fn read(s: &Space, args: &[&str]) -> Value {
    let out = query(s, args);
    assert!(out.status.success(), "{}", stderr(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// What it says of a source of a target.
fn source<'v>(all: &'v Value, target: &str, path: &str) -> &'v Value {
    let sources = all["targets"][target]["sources"].as_array().unwrap_or_else(|| panic!("no {target} in {all:#}"));
    sources.iter().find(|s| s["path"] == path).unwrap_or_else(|| panic!("no {path} in {sources:#?}"))
}

fn has(list: &Value, item: &str) -> bool {
    list.as_array().unwrap().iter().any(|i| i == item)
}

#[test]
fn query_lists_what_a_source_reads() {
    let s = Space::small();
    s.edit("text/robin.toml", "[library.text]", "[library.text]\nunity = 8");
    let all = read(&s, &["debug"]);
    assert_eq!((&all["version"], &all["build"]), (&json!(1), &json!("debug")));
    // Also in a library whose sources go in batches.
    let length = source(&all, "text", "text/src/length.cpp");
    assert!(has(&length["reads"], "text/src/length.cpp"), "{length:#}");
    let words = source(&all, "text", "text/src/words.cppm");
    assert!(has(&words["reads"], "text/include/shout.h"), "{words:#}");
    assert!(has(&length["flags"], "-Og"), "{length:#}");
    assert_eq!(length["language"], "c++");
    let text = &all["targets"]["text"];
    assert_eq!((&text["kind"], &text["folder"]), (&json!("library"), &json!("text")));
    assert_eq!(text["outputs"], json!([".robin/out/debug/libtext.a"]));
}

#[test]
fn query_follows_imports_to_their_sources() {
    let s = Space::small();
    let all = read(&s, &["debug", "app"]);
    let app = source(&all, "app", "app/app.cpp");
    assert_eq!(app["imports"]["text"], "text/src/text.cppm", "{app:#}");
    assert!(app["imports"]["std"].is_string(), "{app:#}");
    // The library it imports from is there too, although only `app` was asked for.
    let text = source(&all, "text", "text/src/text.cppm");
    assert_eq!(text["provides"], "text");
    assert_eq!(text["imports"]["text:words"], "text/src/words.cppm", "{text:#}");
    assert_eq!(all["targets"]["app"]["deps"], json!(["text"]));
}

#[test]
fn query_compiles_nothing() {
    let s = Space::small();
    s.put("gen/make.sh", "cat gen/in > \"$1/made.cpp\"\n");
    s.put("gen/in", "int made() { return 1; }\n");
    s.put(
        "gen/robin.toml",
        "[command.make]\nrun = [\"{sh}\", \"gen/make.sh\", \"{out}\"]\ninputs = [\"make.sh\", \"in\"]\n\
         outputs = [\"made.cpp\"]\n[library.gen]\nsources = [\"{make}/made.cpp\"]\n",
    );
    s.edit("robin.toml", "[toolchain.host]", "[tool.sh]\nfind = [\"sh\"]\n\n[toolchain.host]");
    let report = s.dir.path().join("report.json");
    let all = read(&s, &["debug", "--report", report.to_str().unwrap()]);
    let made = all["targets"]["gen"]["sources"][0]["path"].as_str().unwrap();
    assert!(s.root.join(made).is_file(), "{made}");
    let report: common::Report = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(report.list(), ["command make"]);
    assert!(!s.root.join(".robin/out").exists());
    assert!(!files(&s.root.join(".robin")).iter().any(|f| f.extension().is_some_and(|e| e == "pcm" || e == "gcm")));

    // It leaves what is built alone.
    s.build(&["debug"]);
    let before = s.outputs();
    read(&s, &["debug"]);
    assert_eq!(before, s.outputs());
}

#[test]
fn query_shows_overridden_options() {
    let s = Space::small();
    assert_eq!(read(&s, &["debug"])["options"], json!({"greeting": "hello"}));
    assert_eq!(read(&s, &["debug", "--option", "greeting=goodbye"])["options"], json!({"greeting": "goodbye"}));
    s.edit(
        "robin.toml",
        "[option.greeting]",
        "[option.only]\ndefault = \"\"\n[option.dirs]\ndefault = []\n[option.greeting]",
    );
    let changed = read(&s, &["debug", "--option", "only=a,b", "--option", "dirs=a,b"]);
    assert_eq!(changed["options"], json!({"greeting": "hello", "only": "a,b", "dirs": ["a", "b"]}));
}

#[test]
fn paths_are_relative_to_the_root() {
    let s = Space::small();
    let out = query(&s, &["debug"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let root = std::fs::canonicalize(&s.root).unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    for root in [root.to_str().unwrap(), s.root.to_str().unwrap()] {
        assert!(!text.contains(root), "{root} in {text}");
    }
}

#[test]
fn query_lists_tests_and_what_programs_link() {
    let s = Space::small();
    s.put("prog/main.cpp", "int main() {}\n");
    s.put(
        "prog/robin.toml",
        "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"text\"]\n[test.runs]\nrun = \"prog\"\nargs = [\"-x\"]\n\
         labels = [\"slow\"]\n",
    );
    let all = read(&s, &["debug"]);
    assert_eq!(all["targets"]["prog"]["links"], json!(["text"]));
    let test = &all["tests"]["runs"];
    assert_eq!(
        (&test["run"], &test["args"], &test["labels"], &test["folder"]),
        (&json!("prog"), &json!(["-x"]), &json!(["slow"]), &json!("prog"))
    );
    // Naming targets leaves out the tests of others.
    assert_eq!(read(&s, &["debug", "text"])["tests"], json!({}));
}

#[test]
fn an_unknown_target_is_a_mistake() {
    let s = Space::small();
    let out = query(&s, &["debug", "nothing"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("there is no target `nothing`"), "{}", stderr(&out));
    assert!(out.stdout.is_empty());
}

#[test]
fn query_names_the_emulator() {
    let s = Space::small();
    assert!(read(&s, &["debug"]).get("emulator").is_none());
    s.edit("robin.toml", "[platform.host]", "[platform.host]\nemulator = [\"no-such-emulator\", \"-L\"]");
    assert_eq!(read(&s, &["debug"])["emulator"], json!(["no-such-emulator", "-L"]));
}
