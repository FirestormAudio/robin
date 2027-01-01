//! Lists of what another linker has to link.
mod common;
use common::{Space, stderr};
use serde_json::Value;
#[cfg(target_os = "linux")]
use std::process::Command;

/// `bundle` needs `two`, which needs `one`. `extra` is nobody's.
fn space() -> Space {
    let s = Space::small();
    s.put("one/robin.toml", "[library.one]\nsources = [\"one.cpp\"]\n[library.extra]\nsources = [\"extra.cpp\"]\n");
    s.put("one/one.cpp", "int one() { return 1; }\n");
    s.put("one/extra.cpp", "int extra() { return 1; }\n");
    let two = "[library.two]\nsources = [\"two.cpp\"]\nprivate_deps = [\"one\"]\nlink_flags = [\"-Wl,-z,now\"]\nsystem_libs = [\"m\"]\n";
    s.put("two/robin.toml", two);
    s.put("two/two.cpp", "int one();\nextern \"C\" int two() { return one() + 1; }\n");
    s.put("list/robin.toml", "[link_list.bundle]\ndeps = [\"two\"]\nlink_whole = [\"one\"]\n");
    s
}

fn list(s: &Space, build: &str) -> Value {
    serde_json::from_str(&s.read(&format!(".robin/out/{build}/bundle.link.json"))).unwrap()
}

fn texts(value: &Value, key: &str) -> Vec<String> {
    let all = value.as_array().unwrap().iter();
    all.map(|v| if key.is_empty() { v } else { &v[key] }.as_str().unwrap().to_string()).collect()
}

fn refused(s: &Space, what: &str) {
    let out = s.try_build(&["debug"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains(what), "{}", stderr(&out));
}

#[test]
fn lists_what_a_program_would_be_linked_with() {
    let s = space();
    let made = s.build(&["debug:bundle"]).list();
    assert!(!made.iter().any(|a| a.contains("extra")), "{made:?}");
    let list = list(&s, "debug");
    assert_eq!((&list["version"], &list["name"], &list["build"]), (&1.into(), &"bundle".into(), &"debug".into()));
    let archives = &list["archives"];
    // Each before those it needs.
    assert_eq!(texts(archives, "target"), ["two", "one"]);
    let names: Vec<String> = texts(archives, "path").iter().map(|p| p.rsplit('/').next().unwrap().into()).collect();
    assert_eq!(names, ["libtwo.a", "libone.a"]);
    assert_eq!(texts(archives, "kind"), ["library", "library"]);
    assert_eq!((&archives[0]["whole"], &archives[1]["whole"]), (&false.into(), &true.into()));
    assert!(texts(archives, "path").iter().all(|path| s.root.join(path).is_file()));
    assert_eq!(
        (texts(&list["link_flags"], ""), texts(&list["system_libs"], "")),
        (vec!["-Wl,-z,now".into()], vec!["m".into()])
    );
    assert_eq!(list["objects"], Value::Array(vec![]));
}

#[test]
fn says_how_it_was_built() {
    let s = space();
    let root = s.read("robin.toml") + "\n[option.bench]\nvalues = [\"off\", \"on\"]\ndefault = \"off\"\n";
    s.put("robin.toml", &root);
    s.build(&["release:bundle"]);
    let first = list(&s, "release");
    assert_eq!((&first["platform"], &first["profile"]), (&"host".into(), &"opt".into()));
    assert_eq!(first["options"], serde_json::json!({ "bench": "off", "greeting": "hello" }));
    let compiler = first["compiler"].as_str().unwrap();
    assert!(s.root.join(compiler).is_file(), "{compiler}");
    // Clang's lists have never named it, and stay as they are.
    let archiver = first.get("archiver").map(|path| path.as_str().unwrap());
    let expected = compiler.replace(&common::compiler(), &common::archiver());
    assert_eq!(archiver, common::gcc().then_some(expected.as_str()));
    assert!(archiver.is_none_or(|path| s.root.join(path).is_file()), "{archiver:?}");
    // Whoever links it goes by the file, so it changes though no archive does.
    s.build(&["release:bundle", "--option", "bench=on"]);
    let second = list(&s, "release");
    assert_eq!((&second["options"]["bench"], &second["archives"]), (&"on".into(), &first["archives"]));
}

#[test]
fn changes_only_if_an_archive_does() {
    let s = space();
    s.build(&["release:bundle"]);
    let path = s.root.join(".robin/out/release/bundle.link.json");
    let time = || std::fs::metadata(&path).unwrap().modified().unwrap();
    let (first, hashes) = (time(), texts(&list(&s, "release")["archives"], "hash"));
    s.put("two/two.cpp", &(s.read("two/two.cpp") + "// more, which debug information would show\n"));
    s.build(&["release:bundle"]);
    assert_eq!(time(), first);
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["release:bundle"]);
    let now = texts(&list(&s, "release")["archives"], "hash");
    assert!(time() != first && now[0] == hashes[0] && now[1] != hashes[1]);
    // It is there again if somebody has removed it.
    let archive = s.root.join(&texts(&list(&s, "release")["archives"], "path")[1]);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&archive).unwrap();
    s.build(&["release:bundle"]);
    assert!(path.is_file() && archive.is_file());
}

/// Otherwise a program could be linked with one library from before a change and one from after it.
#[test]
fn a_failed_build_leaves_the_list_and_its_files_as_they_were() {
    let s = space();
    s.build(&["debug"]);
    let contents = || -> Vec<Vec<u8>> {
        let paths = texts(&list(&s, "debug")["archives"], "path");
        paths.iter().map(|path| std::fs::read(s.root.join(path)).unwrap()).collect()
    };
    let before = contents();
    s.edit("one/one.cpp", "return 1", "return 2");
    s.put("two/two.cpp", "nonsense\n");
    assert!(!s.try_build(&["debug", "--keep-going"]).status.success());
    assert!(contents() == before);
}

/// Makes it so that every file no list names has not been named for `minutes`.
fn unlisted_for(s: &Space, minutes: u64) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(minutes * 60);
    for path in common::files(&s.root.join(".robin/link")).iter().filter(|path| path.ends_with("unlisted")) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(then).unwrap();
    }
}

/// A program that links by an older list may still be at it.
#[test]
fn an_archive_goes_an_hour_after_the_last_list_that_names_it() {
    let s = space();
    let archives = || texts(&list(&s, "debug")["archives"], "path");
    let is_there = |path: &str| s.root.join(path).is_file();
    s.build(&["debug:bundle"]);
    let first = archives();
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    let second = archives();
    assert!(first[0] == second[0] && first[1] != second[1]);
    unlisted_for(&s, 50);
    s.build(&["debug:bundle"]);
    assert!(is_there(&first[1]));
    unlisted_for(&s, 70);
    s.build(&["debug:bundle"]);
    assert!(!s.root.join(&first[1]).parent().unwrap().exists());
    assert!(second.iter().all(|path| is_there(path)));
    // It comes back from the cache.
    s.edit("one/one.cpp", "return 2", "return 1");
    s.build(&["debug:bundle"]);
    assert!(archives() == first && first.iter().all(|path| is_there(path)));
}

#[test]
fn an_archive_that_is_listed_again_stays() {
    let s = space();
    s.build(&["debug:bundle"]);
    let first = texts(&list(&s, "debug")["archives"], "path");
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    unlisted_for(&s, 70);
    s.edit("one/one.cpp", "return 2", "return 1");
    s.build(&["debug:bundle"]);
    assert!(first.iter().all(|path| s.root.join(path).is_file()));
    // Its hour begins anew.
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    s.build(&["debug:bundle"]);
    assert!(first.iter().all(|path| s.root.join(path).is_file()));
}

#[test]
fn an_archive_in_the_list_of_another_build_stays() {
    let s = space();
    s.build(&["debug:bundle", "release:bundle"]);
    let release = texts(&list(&s, "release")["archives"], "path");
    let debug = texts(&list(&s, "debug")["archives"], "path");
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    unlisted_for(&s, 70);
    s.build(&["debug:bundle"]);
    assert!(!s.root.join(&debug[1]).exists());
    assert!(release.iter().all(|path| s.root.join(path).is_file()));
}

/// `bundle` with a library of two sources.
#[cfg(target_os = "linux")]
fn pair() -> Space {
    let s = space();
    s.edit("one/robin.toml", "\"one.cpp\"", "\"one.cpp\", \"same.cpp\"");
    s.put("one/same.cpp", "int same() { return 1; }\n");
    s
}

/// The objects of the list's archives, which have to be there.
#[cfg(target_os = "linux")]
fn members(s: &Space) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for path in texts(&list(s, "debug")["archives"], "path") {
        let archive = s.root.join(path);
        assert!(std::fs::read(&archive).unwrap().starts_with(b"!<thin>\n"));
        let out = Command::new(common::program(&common::archiver())).arg("t").arg(&archive).output().unwrap();
        found.extend(String::from_utf8(out.stdout).unwrap().lines().map(|path| s.root.join(path)));
    }
    found.into_iter().map(|path| path.canonicalize().unwrap()).collect()
}

/// A change to one source would otherwise leave a copy of all the others.
#[cfg(target_os = "linux")]
#[test]
fn archives_share_the_objects_that_stay_the_same() {
    let s = pair();
    let objects = || {
        let files = common::files(&s.root.join(".robin/link"));
        files.into_iter().filter(|path| path.extension().is_some_and(|ending| ending == "o")).count()
    };
    s.build(&["debug:bundle"]);
    let first = members(&s);
    assert_eq!((first.len(), objects()), (3, 3));
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    let second = members(&s);
    assert_eq!(second.iter().filter(|path| first.contains(path)).count(), 2);
    assert_eq!(objects(), 4);
    // One that no list names any more goes, and those that another archive has too stay.
    unlisted_for(&s, 70);
    s.build(&["debug:bundle"]);
    assert_eq!((members(&s), objects()), (second, 3));
    assert_eq!(list(&s, "debug")["archives"][0]["thin"], true);
}

/// People copy that one elsewhere.
#[cfg(target_os = "linux")]
#[test]
fn a_library_in_the_folder_of_outputs_is_whole() {
    let s = pair();
    s.build(&["debug:bundle"]);
    assert!(!s.root.join(".robin/out/debug/libone.a").exists());
    let made = s.build(&["debug"]).list();
    assert!(made.contains(&"archive one".into()), "{made:?}");
    assert!(std::fs::read(s.root.join(".robin/out/debug/libone.a")).unwrap().starts_with(b"!<arch>\n"));
    s.edit("one/one.cpp", "return 1", "return 2");
    assert_eq!(s.build(&["debug"]).list(), ["archive one", "compile one/one.cpp", "list bundle"]);
    members(&s);
}

#[cfg(target_os = "linux")]
#[test]
fn another_checkout_gets_the_objects_too() {
    let first = pair();
    let mut second = pair();
    second.cache = first.cache.clone();
    first.build(&["debug:bundle"]);
    assert_eq!(second.build(&["debug:bundle"]).list(), ["list bundle"]);
    assert_eq!(members(&second).len(), 3);
    // One that somebody removed comes back.
    std::fs::remove_file(&members(&second)[0]).unwrap();
    second.build(&["debug:bundle"]);
    assert_eq!(members(&second).len(), 3);
}

/// What an archive that cannot be read names is not known, so nothing goes.
#[cfg(target_os = "linux")]
#[test]
fn a_damaged_archive_keeps_everything() {
    let s = pair();
    s.build(&["debug:bundle", "release:bundle"]);
    s.edit("one/one.cpp", "return 1", "return 2");
    s.build(&["debug:bundle"]);
    unlisted_for(&s, 70);
    let count = || common::files(&s.root.join(".robin/link")).len();
    let before = count();
    let path = s.root.join(&texts(&list(&s, "release")["archives"], "path")[1]);
    std::fs::write(path, "!<thin>\nnonsense").unwrap();
    s.build(&["debug:bundle"]);
    assert_eq!(count(), before);
}

#[test]
fn changes_with_a_file_that_its_flags_name() {
    let s = space();
    s.put("list/names.txt", "{ one; };\n");
    s.edit("list/robin.toml", "deps", "link_flags = [\"-Wl,--version-script=list/names.txt\"]\ndeps");
    s.build(&["debug:bundle"]);
    let files = || list(&s, "debug")["files"].clone();
    let before = files();
    assert_eq!(texts(&before, "path"), ["list/names.txt"]);
    s.put("list/names.txt", "{ one; two; };\n");
    s.build(&["debug:bundle"]);
    assert_ne!(files(), before);
}

#[test]
fn has_the_objects_of_std() {
    let s = space();
    s.put(
        "two/two.cpp",
        "import std;\nint one();\nextern \"C\" int two() { return one() + (sizeof(std::string) > 0); }\n",
    );
    s.build(&["debug:bundle"]);
    let list = list(&s, "debug");
    let paths = texts(&list["objects"], "path");
    assert!(!paths.is_empty() && paths.iter().all(|p| s.root.join(p).is_file()), "{paths:?}");
}

#[test]
fn is_no_library_or_program() {
    let s = space();
    s.edit("list/robin.toml", "deps", "flags = [\"-g\"]\ndeps");
    refused(&s, "link list `bundle`: `flags` is for libraries, executables and plugins");
    s.edit("list/robin.toml", "flags = [\"-g\"]\n", "");
    s.edit("one/robin.toml", "[library.extra]", "[library.extra]\ndeps = [\"bundle\"]");
    refused(&s, "`bundle` is a link list, which nothing can depend on");
}

#[test]
fn query_describes_it() {
    let s = space();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    let out =
        command.args(["query", "debug", "bundle", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let bundle = &serde_json::from_slice::<Value>(&out.stdout).unwrap()["targets"]["bundle"];
    assert_eq!(
        (bundle["kind"].as_str(), texts(&bundle["links"], "")),
        (Some("link list"), vec!["two".into(), "one".into()])
    );
    assert_eq!(texts(&bundle["outputs"], ""), [".robin/out/debug/bundle.link.json"]);
}

/// Reads what it needs and nothing else, so that new keys do no harm.
#[cfg(target_os = "linux")]
const BUILD_SCRIPT: &str = r#"
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let list = root.join(".robin/out/debug/bundle.link.json");
    println!("cargo:rerun-if-changed={}", list.display());
    let text = std::fs::read_to_string(&list).unwrap();
    for part in text.split("\"path\":\"").skip(1) {
        let path = root.join(part.split('"').next().unwrap());
        println!("cargo:rustc-link-arg={}", path.display());
    }
}
"#;

/// Cargo builds the program again only if what it links has changed.
#[cfg(target_os = "linux")]
#[test]
fn cargo_can_link_by_it() {
    let s = space();
    s.put("rust/Cargo.toml", "[package]\nname = \"user\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n");
    s.put("rust/build.rs", BUILD_SCRIPT);
    let main = "unsafe extern \"C\" { fn two() -> i32; }\nfn main() { std::process::exit(unsafe { two() }) }\n";
    s.put("rust/src/main.rs", main);
    let build = || {
        s.build(&["debug:bundle"]);
        let out = Command::new("cargo")
            .args(["build", "--offline"])
            .current_dir(s.root.join("rust"))
            .env("CARGO_TARGET_DIR", s.root.join("rust/target"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        let code = Command::new(s.root.join("rust/target/debug/user")).status().unwrap().code();
        (stderr(&out).contains("Compiling"), code)
    };
    assert_eq!(build(), (true, Some(2)));
    assert_eq!(build(), (false, Some(2)));
    s.edit("one/one.cpp", "return 1", "return 4");
    assert_eq!(build(), (true, Some(5)));
    s.edit("one/extra.cpp", "return 1", "return 4");
    assert_eq!(build(), (false, Some(5)));
}

/// As docs/link-lists.md shows it.
#[cfg(target_os = "linux")]
#[test]
fn a_product_can_link_by_it() {
    let s = space();
    s.put("robin.toml", &(s.read("robin.toml") + "\n[tool.sh]\nfind = [\"sh\"]\n"));
    s.put("rust/Cargo.toml", "[package]\nname = \"user\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n");
    let list = "root.join(\".robin/out/debug/bundle.link.json\")";
    s.put("rust/build.rs", &BUILD_SCRIPT.replace(list, "root.join(std::env::var(\"APP_LIST\").unwrap())"));
    let main = "unsafe extern \"C\" { fn two() -> i32; }\nfn main() { std::process::exit(unsafe { two() }) }\n";
    s.put("rust/src/main.rs", main);
    s.put(
        "rust/robin.toml",
        "[product.user]\nrun = [\"{sh}\", \"rust/build.sh\", \"{out}\", \"{jobs}\"]\nenv.APP_LIST = \"{bundle}\"\n\
         outputs = [\"user\"]\n",
    );
    s.put(
        "rust/build.sh",
        "set -e\n\
         cargo build --offline --release --manifest-path rust/Cargo.toml --target-dir rust/target --jobs \"$2\"\n\
         cp rust/target/release/user \"$1\"\n",
    );
    let run = || Command::new(s.root.join(".robin/out/debug/user")).status().unwrap().code();
    s.build(&["debug:user"]);
    assert_eq!(run(), Some(2));
    s.edit("one/one.cpp", "return 1", "return 4");
    s.build(&["debug:user"]);
    assert_eq!(run(), Some(5));
}

/// What only a link list needs is fetched for it.
#[test]
fn its_dependencies_are_fetched() {
    let s = space();
    let fetch = "\n[fetch.far]\ngit = \"/no/such/repository\"\ncommit = \"0123456789012345678901234567890123456789\"\nmanifest = \"far.toml\"\n";
    s.put("robin.toml", &(s.read("robin.toml") + fetch));
    s.put("far.toml", "[library.far]\npublic.include_dirs = [\".\"]\n");
    s.edit("list/robin.toml", "[\"two\"]", "[\"two\", \"far\"]");
    let out = s.try_build(&["debug:bundle"]);
    assert!(!out.status.success() && stderr(&out).contains("no/such/repository"), "{}", stderr(&out));
}

#[test]
fn finds_a_script_joined_to_its_flag() {
    let s = space();
    s.put("list/a.ld", "one");
    for flag in ["-Tlist/a.ld", "-Wl,-Tlist/a.ld", "-Wl,-T,list/a.ld"] {
        s.put("list/robin.toml", &format!("[link_list.bundle]\ndeps = [\"two\"]\nlink_flags = [\"{flag}\"]\n"));
        s.build(&["debug:bundle"]);
        assert_eq!(texts(&list(&s, "debug")["files"], "path"), ["list/a.ld"], "{flag}");
    }
}
