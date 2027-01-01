//! Dependencies that are fetched. Everything here comes from this disk.
mod common;
use common::{Space, stderr};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(program: &str, args: &[&str], dir: &Path) -> String {
    let mut command = Command::new(program);
    command.args(args).current_dir(dir).env("GIT_CONFIG_GLOBAL", dir.join("none")).env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{program} {args:?}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

const LIBRARY: [(&str, &str); 3] = [
    ("include/dep.h", "#pragma once\nint dep();\n"),
    ("src/dep.cpp", "#include \"dep.h\"\nint dep() { return 7; }\n"),
    ("docs/.hidden/notes.txt", "not code\n"),
];
const MANIFEST: &str = "[library.dep]\nsources = [\"src/*.cpp\"]\npublic.include_dirs = [\"include\"]\n";

/// A repository with a small library, its folder and its commit.
fn repository(s: &Space) -> (PathBuf, String) {
    let dir = s.dir.path().join("dep.git");
    write(&dir, &LIBRARY);
    run("git", &["init", "-q", "-b", "main"], &dir);
    run("git", &["add", "."], &dir);
    run("git", &["commit", "-q", "-m", "one"], &dir);
    let commit = run("git", &["rev-parse", "HEAD"], &dir);
    (dir, commit)
}

/// The fixture, whose `app` uses the library that `fetch` says how to get.
fn user(s: &Space, fetch: &str) {
    s.put("robin.toml", &format!("{}\n[fetch.dep]\nmanifest = \"deps/dep.toml\"\n{fetch}\n", s.read("robin.toml")));
    s.put("deps/dep.toml", MANIFEST);
    s.edit("app/robin.toml", "deps = [\"text\"]", "deps = [\"text\", \"dep\"]");
    s.put("app/other.cpp", "#include <dep.h>\nint other() { return dep(); }\n");
}

fn git(dir: &Path, commit: &str) -> String {
    format!("git = {:?}\ncommit = \"{commit}\"", dir.display().to_string())
}

fn from_git() -> (Space, PathBuf) {
    let s = Space::small();
    let (dir, commit) = repository(&s);
    user(&s, &git(&dir, &commit));
    (s, dir)
}

/// Robin has its programs' names from PATH, so another `git` or `curl` can stand in for the real one.
fn failure(s: &Space, args: &[&str]) -> String {
    let out = s.try_build(args);
    assert!(!out.status.success(), "it built");
    stderr(&out)
}

#[test]
fn builds_a_fetched_library() {
    let (s, _) = from_git();
    s.build(&["debug"]);
    assert_eq!(s.read(".robin/fetch/dep/docs/.hidden/notes.txt"), "not code\n");
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
    // Only what was asked for is put out.
    assert!(!s.outputs().contains_key("debug/libdep.a"));
    assert_eq!(s.build(&["debug:dep"]).list(), ["archive dep", "compile .robin/fetch/dep/src/dep.cpp"]);
    assert!(s.outputs().contains_key("debug/libdep.a"));
}

#[test]
fn its_own_manifest_is_used_if_none_is_given() {
    let s = Space::small();
    let dir = s.dir.path().join("dep.git");
    write(&dir, &[("robin.toml", MANIFEST)]);
    let (dir, commit) = repository(&s);
    user(&s, &git(&dir, &commit));
    s.edit("robin.toml", "manifest = \"deps/dep.toml\"\n", "");
    s.build(&["debug"]);
}

#[test]
fn a_placeholder_names_its_folder() {
    let (s, _) = from_git();
    s.edit("app/robin.toml", ", \"dep\"]", "]\ninclude_dirs = [\"{dep}/include\"]");
    s.build(&["debug"]);
}

#[test]
fn branch_name_is_refused() {
    let s = Space::small();
    let (dir, commit) = repository(&s);
    for name in ["main", &commit[..12]] {
        let s = Space::small();
        user(&s, &git(&dir, name));
        let out = s.try_build(&["debug"]);
        assert!(out.status.code() == Some(2) && stderr(&out).contains("full commit"), "{}", stderr(&out));
    }
}

#[test]
fn a_dependency_that_only_a_list_names_is_fetched() {
    for line in ["sources", "when.debug.sources"] {
        let (s, _) = from_git();
        s.edit("app/robin.toml", ", \"dep\"]", "]\nuse = [\"dep_headers\"]");
        s.put("app/more.txt", "{dep}/src/dep.cpp\n");
        if line == "sources" {
            s.edit("app/robin.toml", "sources = [", "sources = [\"@more.txt\", ");
        } else {
            s.edit("app/robin.toml", "use = ", "when.debug.sources = [\"@more.txt\"]\nuse = ");
        }
        let preset = "\n[preset.dep_headers]\nflags = [\"-I.robin/fetch/dep/include\"]\n";
        s.put("robin.toml", &(s.read("robin.toml") + preset));
        let list = s.build(&["debug:app"]).list();
        assert!(list.contains(&"compile .robin/fetch/dep/src/dep.cpp".to_string()), "{line}: {list:?}");
    }
}

#[test]
fn unused_dependencies_are_not_fetched() {
    let (s, dir) = from_git();
    std::fs::remove_dir_all(dir).unwrap();
    for described in [true, false] {
        if !described {
            s.edit("robin.toml", "manifest = \"deps/dep.toml\"\n", "");
        }
        s.build(&["debug:text"]);
        assert!(!s.root.join(".robin/fetch").exists());
        assert!(failure(&s, &["debug:app"]).contains("cannot fetch `dep`"));
    }
}

#[test]
fn a_product_fetches_what_it_needs() {
    for described in [true, false] {
        let (s, dir) = from_git();
        // Another that nothing of the product's needs, and that is not there.
        let gone = git(&s.dir.path().join("gone.git"), &"0".repeat(40));
        let manifest = if described { "manifest = \"deps/gone.toml\"\n" } else { "" };
        s.put("robin.toml", &format!("{}\n[fetch.gone]\n{manifest}{gone}\n", s.read("robin.toml")));
        s.put("deps/gone.toml", "[library.gone]\nsources = [\"gone.cpp\"]\n");
        s.put("other/robin.toml", "[library.other]\nsources = [\"{gone}/a.cpp\"]\n");
        s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"dep\"]\n");
        s.put("prog/main.cpp", "#include <dep.h>\nint main() { return dep() - 7; }\n");
        s.edit(
            "prog/robin.toml",
            "[exe",
            "[product.pack]\nrun = [\"{prog}\", \"{out}\"]\nenv.A = \"f() { echo; }\"\noutputs = [\"a\"]\n[exe",
        );
        // The program writes nothing, so the product fails, but only after that was built.
        let said = stderr(&s.try_build(&["debug:pack"]));
        assert!(!said.contains("gone"), "{said}");
        assert!(s.root.join(".robin/fetch/dep").is_dir(), "{said}");
        assert!(!s.root.join(".robin/fetch/gone").exists());
        drop(dir);
    }
}

#[test]
fn a_check_looks_at_the_fetched_programs_of_products() {
    let (s, _) = from_git();
    s.put("deps/dep.toml", &format!("{MANIFEST}[executable.maker]\nsources = [\"src/dep.cpp\"]\n"));
    s.put("pack/robin.toml", "[product.pack]\nrun = [\"{maker}\", \"{out}\"]\noutputs = [\"a\"]\n");
    let check = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
        command.args(["check", "debug", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap()
    };
    // It cannot find its header.
    let out = check();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("dep.h"), "{}", stderr(&out));
    s.edit("deps/dep.toml", "[executable.maker]", "[executable.maker]\ninclude_dirs = [\"include\"]");
    let out = check();
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn a_build_that_leaves_out_all_of_the_workspace_builds_nothing() {
    let (s, _) = from_git();
    s.edit("app/robin.toml", "[library.app]", "[library.app]\nonly = [\"release\"]");
    s.edit("text/robin.toml", "[library.text]", "[library.text]\nonly = [\"release\"]");
    assert_eq!(s.build(&["debug"]).list(), [""; 0]);
}

#[test]
fn a_program_links_a_fetched_library() {
    let (s, _) = from_git();
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"dep\"]\n");
    s.put("prog/main.cpp", "#include <dep.h>\nint main() { return dep() - 7; }\n");
    // A program for Windows itself is beyond Robin.
    if cfg!(unix) {
        s.build(&["debug:prog"]);
        assert!(Command::new(s.root.join(".robin/out/debug/prog")).status().unwrap().success());
    }
}

#[test]
fn second_build_needs_no_network() {
    let (s, dir) = from_git();
    s.build(&["debug"]);
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(s.root.join(".robin")).unwrap();
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn edited_copy_is_restored() {
    let (s, _) = from_git();
    s.build(&["debug"]);
    s.edit(".robin/fetch/dep/src/dep.cpp", "7", "8");
    s.put(".robin/fetch/dep/src/more.cpp", "#error not theirs\n");
    std::fs::remove_file(s.root.join(".robin/fetch/dep/include/dep.h")).unwrap();
    assert_eq!(s.build(&["debug"]).list(), Vec::<String>::new());
    assert!(s.read(".robin/fetch/dep/src/dep.cpp").contains('7'));
    assert!(!s.root.join(".robin/fetch/dep/src/more.cpp").exists());
}

#[test]
fn putting_edits_back_is_said() {
    let (s, dir) = from_git();
    let build = |args: &[&str]| {
        let out = s.try_build(args);
        assert!(out.status.success(), "{}", stderr(&out));
        stderr(&out)
    };
    assert!(!build(&["debug"]).contains("changed"));
    s.edit(".robin/fetch/dep/src/dep.cpp", "7", "8");
    let said = build(&["debug"]);
    assert!(said.contains(".robin/fetch/dep/src/dep.cpp") && said.contains("changed"), "{said}");
    assert!(!build(&["debug"]).contains("changed"));
    // Another version changes the files too, and that was asked for.
    let old = run("git", &["rev-parse", "HEAD"], &dir);
    write(&dir, &[("src/dep.cpp", "#include \"dep.h\"\nint dep() { return 9; }\n")]);
    run("git", &["commit", "-q", "-a", "-m", "two"], &dir);
    s.edit("robin.toml", &old, &run("git", &["rev-parse", "HEAD"], &dir));
    assert!(!build(&["debug"]).contains("changed"));
    // Nobody need have changed anything for a file to be there, such as one that a tool keeps beside its own.
    s.put(".robin/fetch/dep/src/made.pyc", "x");
    let said = build(&["debug"]);
    assert!(said.contains("removed .robin/fetch/dep/src/made.pyc") && !said.contains("changed"), "{said}");
}

#[cfg(unix)]
#[test]
fn a_version_that_only_changes_what_can_run_is_followed() {
    use std::os::unix::fs::PermissionsExt;
    let (s, dir) = from_git();
    s.build(&["debug"]);
    let path = s.root.join(".robin/fetch/dep/src/dep.cpp");
    let can_run = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o111 != 0;
    assert!(!can_run());
    for (mode, expected) in [("+x", true), ("-x", false)] {
        let old = run("git", &["rev-parse", "HEAD"], &dir);
        run("git", &["update-index", &format!("--chmod={mode}"), "src/dep.cpp"], &dir);
        run("git", &["commit", "-q", "-m", mode], &dir);
        s.edit("robin.toml", &old, &run("git", &["rev-parse", "HEAD"], &dir));
        s.build(&["debug"]);
        assert_eq!(can_run(), expected);
    }
}

#[test]
fn rehash_reads_fetched_files_again() {
    let (s, _) = from_git();
    s.build(&["debug"]);
    // Until then, files are too new for their timestamps to be trusted.
    std::thread::sleep(std::time::Duration::from_millis(2200));
    s.build(&["debug"]);
    let state = s.read(".robin/hashes.json");
    let at = state.find("fetch/dep/src/dep.cpp").expect("it is remembered");
    let at = at + state[at..].find("\"hash\":\"").unwrap() + 8;
    let wrong = format!("{}{}{}", &state[..at], "0".repeat(64), &state[at + 64..]);
    s.put(".robin/hashes.json", &wrong);
    let said = stderr(&s.try_build(&["debug", "--rehash"]));
    assert!(!said.contains("changed"), "{said}");
    s.put(".robin/hashes.json", &wrong);
    let said = stderr(&s.try_build(&["debug"]));
    assert!(said.contains("changed"), "{said}");
}

/// Git for Windows checks links out as files that hold where they lead.
#[test]
fn links_in_a_repository_are_followed() {
    let s = Space::small();
    let (dir, _) = repository(&s);
    std::fs::rename(dir.join("src"), dir.join("real")).unwrap();
    write(&dir, &[("to", "real")]);
    let blob = run("git", &["hash-object", "-w", "to"], &dir);
    std::fs::remove_file(dir.join("to")).unwrap();
    run("git", &["add", "-A"], &dir);
    run("git", &["update-index", "--add", "--cacheinfo", &format!("120000,{blob},src")], &dir);
    run("git", &["commit", "-q", "-m", "link"], &dir);
    user(&s, &git(&dir, &run("git", &["rev-parse", "HEAD"], &dir)));
    s.build(&["debug"]);
    assert_eq!(s.read(".robin/fetch/dep/src/dep.cpp"), LIBRARY[1].1);
}

#[test]
fn submodules_are_fetched_if_asked_for() {
    let s = Space::small();
    let (inner, _) = repository(&s);
    let outer = s.dir.path().join("outer.git");
    write(&outer, &[("readme", "x\n")]);
    run("git", &["init", "-q", "-b", "main"], &outer);
    // A path beside its own, as is usual on servers.
    let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q", "--name", "inner"];
    run("git", &[&add[..], &[&inner.display().to_string(), "inner"]].concat(), &outer);
    run("git", &["config", "-f", ".gitmodules", "submodule.inner.url", "../dep.git"], &outer);
    run("git", &["add", "-A"], &outer);
    run("git", &["commit", "-q", "-m", "one"], &outer);
    let commit = run("git", &["rev-parse", "HEAD"], &outer);
    user(&s, &format!("{}\nsubmodules = true", git(&outer, &commit)));
    s.put("deps/dep.toml", &MANIFEST.replace("src/", "inner/src/").replace("\"include\"", "\"inner/include\""));
    // Git asks for this before it follows a submodule to this disk.
    let build = || s.command(&["debug"]).env("GIT_ALLOW_PROTOCOL", "file").output().unwrap();
    let out = build();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(s.read(".robin/fetch/dep/inner/src/dep.cpp"), LIBRARY[1].1);
    assert!(!s.root.join(".robin/fetch/dep/inner/.git").exists());
    // Some are not meant to be there.
    let old = run("git", &["rev-parse", "HEAD"], &outer);
    write(&outer, &[("src.cpp", "int outer;\n")]);
    run("git", &["config", "-f", ".gitmodules", "submodule.inner.update", "none"], &outer);
    run("git", &["add", ".gitmodules", "src.cpp"], &outer);
    run("git", &["commit", "-q", "-m", "two"], &outer);
    s.edit("robin.toml", &old, &run("git", &["rev-parse", "HEAD"], &outer));
    let said = stderr(&build());
    assert!(said.contains("inner") && !said.contains("cannot fetch"), "{said}");
    assert!(s.root.join(".robin/fetch/dep/src.cpp").exists());
    // Without the setting, its folder is empty.
    s.edit("robin.toml", "submodules = true", "submodules = false");
    assert!(!build().status.success());
}

/// One file of an archive: its name as it is in there, and its contents, or what it links to.
enum Entry<'a> {
    File(&'a str, &'a str),
    Link(&'a str, &'a str),
    /// The same as another file of the archive.
    Hard(&'a str, &'a str),
}

fn archive(entries: &[Entry]) -> Vec<u8> {
    use std::io::Write;
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    out.write_all(&tarred(entries)).unwrap();
    out.finish().unwrap()
}

fn tarred(entries: &[Entry]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for entry in entries {
        let (Entry::File(name, text) | Entry::Link(name, text) | Entry::Hard(name, text)) = entry;
        let mut header = tar::Header::new_gnu();
        // The crate itself refuses to write some of these names.
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o644);
        match entry {
            Entry::File(..) => {
                header.set_size(text.len() as u64);
                header.set_cksum();
                tar.append(&header, text.as_bytes()).unwrap();
            }
            Entry::Link(..) | Entry::Hard(..) => {
                let hard = matches!(entry, Entry::Hard(..));
                header.set_entry_type(if hard { tar::EntryType::Link } else { tar::EntryType::Symlink });
                header.set_size(0);
                header.set_link_name(text).unwrap();
                header.set_cksum();
                tar.append(&header, &[][..]).unwrap();
            }
        }
    }
    tar.into_inner().unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn from_archive(entries: &[Entry]) -> Space {
    from_bytes(&archive(entries))
}

fn from_bytes(bytes: &[u8]) -> Space {
    let s = Space::small();
    let file = s.dir.path().join("dep.tar.gz");
    std::fs::write(&file, bytes).unwrap();
    user(&s, &format!("url = \"{}\"\nsha256 = \"{}\"", url(&file), sha256(bytes)));
    s
}

fn url(file: &Path) -> String {
    let path = file.display().to_string().replace('\\', "/");
    format!("file://{}{path}", if path.starts_with('/') { "" } else { "/" })
}

fn good() -> Vec<Entry<'static>> {
    vec![
        Entry::File("dep-1.0/include/dep.h", LIBRARY[0].1),
        Entry::File("dep-1.0/real/dep.cpp", LIBRARY[1].1),
        Entry::Link("dep-1.0/src", "real"),
    ]
}

#[test]
fn builds_from_an_archive() {
    let s = from_archive(&good());
    assert_eq!(s.build(&["debug:dep"]).list(), ["archive dep", "compile .robin/fetch/dep/src/dep.cpp"]);
}

#[test]
fn builds_from_other_kinds_of_archives() {
    use std::io::Write;
    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    xz.write_all(&tarred(&good())).unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.add_directory("dep-1.0/include", options).unwrap();
    for entry in good() {
        match entry {
            Entry::File(name, text) => {
                zip.start_file(name, options.unix_permissions(0o755)).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            Entry::Link(name, to) | Entry::Hard(name, to) => zip.add_symlink(name, to, options).unwrap(),
        }
    }
    for bytes in [xz.finish().unwrap(), zip.finish().unwrap().into_inner()] {
        let s = from_bytes(&bytes);
        assert_eq!(s.build(&["debug:dep"]).list(), ["archive dep", "compile .robin/fetch/dep/src/dep.cpp"]);
    }
}

#[test]
fn hard_links_are_copies() {
    let mut entries = good();
    entries.push(Entry::Hard("dep-1.0/include/more/same.h", "dep-1.0/include/dep.h"));
    let s = from_archive(&entries);
    s.build(&["debug:dep"]);
    assert_eq!(s.read(".robin/fetch/dep/include/more/same.h"), LIBRARY[0].1);
}

/// Folders that link to each other can stand for far more files than there are.
#[test]
fn links_that_multiply_without_end_are_refused() {
    let names: Vec<String> = (0..8).map(|n| format!("dep-1.0/loop/{n}")).collect();
    let files: Vec<String> = names.iter().map(|name| format!("{name}/file")).collect();
    let links: Vec<(String, String)> =
        names.iter().flat_map(|name| (0..8).map(move |to| (format!("{name}/to{to}"), format!("../{to}")))).collect();
    let mut entries = good();
    entries.extend(files.iter().map(|name| Entry::File(name, "x")));
    entries.extend(links.iter().map(|(name, to)| Entry::Link(name, to)));
    let s = from_archive(&entries);
    let begun = std::time::Instant::now();
    let mut command = s.command(&["debug"]);
    let mut robin = command.stderr(std::process::Stdio::piped()).spawn().unwrap();
    while robin.try_wait().unwrap().is_none() {
        if begun.elapsed().as_secs() > 20 {
            robin.kill().unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = robin.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("links"), "{}", stderr(&out));
}

#[test]
fn wrong_hash_is_refused() {
    let s = from_archive(&good());
    let text = s.read("robin.toml");
    let at = text.find("sha256 = \"").unwrap() + 10;
    let real = &text[at..at + 64];
    let wrong = "0".repeat(64);
    s.put("robin.toml", &text.replace(real, &wrong));
    let said = failure(&s, &["debug"]);
    assert!(said.contains(real) && said.contains(&wrong) && said.contains("dep"), "{said}");
    assert!(!s.root.join(".robin/fetch/dep").exists());
}

#[test]
fn archive_cannot_write_outside_its_folder() {
    for bad in [
        Entry::File("dep-1.0/../../../../escaped.txt", "x"),
        Entry::File("/tmp/robin-escaped.txt", "x"),
        Entry::Link("dep-1.0/link", "../../../../../secret"),
        Entry::Link("dep-1.0/link", "/etc/passwd"),
    ] {
        let mut entries = good();
        entries.push(bad);
        let s = from_archive(&entries);
        let said = failure(&s, &["debug"]);
        assert!(said.contains("outside"), "{said}");
        assert!(!s.dir.path().join("escaped.txt").exists() && !s.root.join("escaped.txt").exists());
        assert!(!Path::new("/tmp/robin-escaped.txt").exists());
    }
}

#[cfg(unix)]
#[test]
fn interrupted_fetch_is_not_used() {
    use std::os::unix::fs::PermissionsExt;
    let s = from_archive(&good());
    // A `curl` that writes half of the file and then loses the connection.
    let bin = s.dir.path().join("bin");
    write(
        &bin,
        &[("curl", "#!/bin/sh\nwhile [ \"$1\" != -o ]; do shift; done\necho half > \"$2\"\necho lost >&2\nexit 56\n")],
    );
    std::fs::set_permissions(bin.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let out = s.command(&["debug"]).env("PATH", path).output().unwrap();
    assert!(out.status.code() == Some(1) && stderr(&out).contains("lost"), "{}", stderr(&out));
    assert!(!s.root.join(".robin/fetch/dep").exists());
    s.build(&["debug"]);
}

#[test]
fn a_new_commit_can_swap_a_file_and_a_folder() {
    let (s, dir) = from_git();
    s.build(&["debug"]);
    let old = run("git", &["rev-parse", "HEAD"], &dir);
    std::fs::remove_dir_all(dir.join("docs")).unwrap();
    write(&dir, &[("docs", "a file now\n"), ("include/more/x.h", "\n")]);
    run("git", &["add", "-A"], &dir);
    run("git", &["commit", "-q", "-m", "two"], &dir);
    let new = run("git", &["rev-parse", "HEAD"], &dir);
    s.edit("robin.toml", &old, &new);
    s.build(&["debug"]);
    assert_eq!(s.read(".robin/fetch/dep/docs"), "a file now\n");
    s.edit("robin.toml", &new, &old);
    s.build(&["debug"]);
    assert_eq!(s.read(".robin/fetch/dep/docs/.hidden/notes.txt"), "not code\n");
    assert!(!s.root.join(".robin/fetch/dep/include/more").exists());
}

#[test]
fn a_silent_server_is_given_up_on() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || server.incoming().collect::<Vec<_>>());
    let from = [
        format!("url = \"http://127.0.0.1:{port}/a.tar\"\nsha256 = \"{}\"", "0".repeat(64)),
        format!("git = \"http://127.0.0.1:{port}/a\"\ncommit = \"{}\"", "0".repeat(40)),
    ];
    for from in from {
        let s = Space::small();
        user(&s, &from);
        let mut robin = Command::new(env!("CARGO_BIN_EXE_robin"));
        robin.args(["build", "debug", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache);
        let mut robin = robin.env("ROBIN_FETCH_TIMEOUT", "1").stderr(std::process::Stdio::null()).spawn().unwrap();
        let begun = std::time::Instant::now();
        let ended = loop {
            if let Some(status) = robin.try_wait().unwrap() {
                break Some(status);
            }
            if begun.elapsed().as_secs() > 40 {
                robin.kill().unwrap();
                robin.wait().unwrap();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(ended.is_some_and(|status| !status.success()), "{from}: {ended:?}");
    }
}

#[test]
fn query_lists_tests_that_run_tools_beside_a_dependency() {
    let (s, _) = from_git();
    s.edit(
        "robin.toml",
        "[toolchain.host]",
        "[tool.git]\nfind = [\"git\"]\n\n[test.check]\nrun = \"git\"\n\n[toolchain.host]",
    );
    let tests = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
        let out = command.args(["query", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["tests"].clone()
    };
    assert_eq!(tests(&["debug"])["check"]["run"], "git");
    assert_eq!(tests(&["debug", "text"]), serde_json::json!({}));
}

/// Otherwise it would be the first to go when the cache is full, and be downloaded again.
#[test]
fn a_dependency_in_place_counts_as_used() {
    let (s, _) = from_git();
    s.build(&["debug"]);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 60 * 60);
    let entries = common::files(&s.cache);
    let is_header = |path: &&PathBuf| std::fs::read(path).unwrap() == LIBRARY[0].1.as_bytes();
    let header = entries.iter().find(is_header).unwrap();
    std::fs::File::options().write(true).open(header).unwrap().set_modified(old).unwrap();
    s.build(&["debug"]);
    let marked = std::fs::metadata(header).unwrap().modified().unwrap();
    assert!(marked > old + std::time::Duration::from_secs(60 * 60), "{marked:?}");
}
