//! Runs the real program on throwaway workspaces.
#![allow(dead_code)]
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[derive(Debug, Deserialize)]
pub struct Report {
    pub units: usize,
    pub scans: usize,
    pub ran: Vec<Ran>,
    pub ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Ran {
    pub kind: String,
    pub subject: String,
    pub context: String,
}

impl Report {
    /// What ran, as sorted `kind subject`.
    pub fn list(&self) -> Vec<String> {
        let mut all: Vec<String> = self.ran.iter().map(|r| format!("{} {}", r.kind, r.subject)).collect();
        all.sort();
        all
    }
}

/// Whether ROBIN_TEST_COMPILER asks for GCC in place of Clang.
pub fn gcc() -> bool {
    match std::env::var("ROBIN_TEST_COMPILER").as_deref() {
        Err(_) | Ok("" | "clang") => false,
        Ok("gcc") => true,
        Ok(other) => panic!("ROBIN_TEST_COMPILER is clang or gcc, not `{other}`"),
    }
}

/// True if the tests run with GCC, for a test that is only about Clang, for the reason that `why` gives.
pub fn only_clang(why: &str) -> bool {
    if gcc() {
        println!("skipped with GCC: {why}");
    }
    gcc()
}

/// The variable that says where the toolchain is, if not in `/usr`.
pub fn root_variable() -> &'static str {
    if gcc() { "ROBIN_TEST_GCC_ROOT" } else { "ROBIN_TEST_LLVM" }
}

/// What a `[toolchain.<name>]` of the tests starts with.
pub fn toolchain() -> String {
    toolchain_at(&format!("[\"${}\", \"/usr\"]", root_variable()))
}

/// The same for one whose `root` is another, as it is written in robin.toml.
pub fn toolchain_at(root: &str) -> String {
    // Clang's is the default.
    let compiler = if gcc() { format!("\ncompiler = \"{}\"", compiler()) } else { String::new() };
    format!("root = {root}{compiler}")
}

/// The compiler's name in the toolchain's `bin`.
pub fn compiler() -> String {
    if gcc() { std::env::var("ROBIN_TEST_GCC").unwrap_or("g++".into()) } else { "clang++".into() }
}

/// What stands for the compiler in the arguments of a command.
pub fn compiler_in_braces() -> &'static str {
    if gcc() { "{cxx}" } else { "{clang}" }
}

/// The compiler as a printed command shows it, after its folder.
pub fn shown_compiler() -> String {
    format!("{}{} ", compiler(), std::env::consts::EXE_SUFFIX)
}

/// The archiver's name in the toolchain's `bin`.
pub fn archiver() -> String {
    if !gcc() {
        return "llvm-ar".into();
    }
    let compiler = compiler();
    let (before, after) = compiler.rsplit_once("g++").expect("ROBIN_TEST_GCC has g++ in its name");
    format!("{before}gcc-ar{after}")
}

/// The names of all that Robin needs in the toolchain's `bin`.
pub fn programs() -> Vec<String> {
    let more: &[&str] = if gcc() { &["as", "ar", "ld"] } else { &["clang-scan-deps"] };
    [compiler(), archiver()].into_iter().chain(more.iter().map(|name| name.to_string())).collect()
}

pub struct Space {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub cache: PathBuf,
}

impl Space {
    /// A copy of the fixture `small`, with a cache of its own.
    pub fn small() -> Space {
        let dir = tempfile::tempdir().unwrap();
        let (root, cache) = (dir.path().join("w"), dir.path().join("cache"));
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        copy(&fixtures.join("small"), &root);
        let space = Space { dir, root, cache };
        space.edit("robin.toml", "root = [\"$ROBIN_TEST_LLVM\", \"/usr\"]", &toolchain());
        // Robin only cross-compiles on Windows, so there the fixture gets a small library of its own.
        if cfg!(windows) || std::env::var_os("ROBIN_TEST_SMALL_STD").is_some() {
            copy(&fixtures.join("small-std"), &space.root.join("std"));
            space.edit("robin.toml", "\"auto\"", "\"std/modules.json\"");
        }
        space
    }

    pub fn empty() -> Space {
        let dir = tempfile::tempdir().unwrap();
        let (root, cache) = (dir.path().join("w"), dir.path().join("cache"));
        fs::create_dir(&root).unwrap();
        Space { dir, root, cache }
    }

    pub fn put(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }

    pub fn edit(&self, path: &str, from: &str, to: &str) {
        let text = self.read(path);
        assert!(text.contains(from), "{path} has no {from:?}");
        self.put(path, &text.replace(from, to));
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
        command.args(["build", "-C"]).arg(&self.root).args(args).env("ROBIN_CACHE", &self.cache);
        command
    }

    pub fn try_build(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn build(&self, args: &[&str]) -> Report {
        let report = self.dir.path().join(format!("report-{:?}.json", std::thread::current().id()));
        let out = self.command(args).arg("--report").arg(&report).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
    }

    /// What `robin query` says about `build`.
    pub fn query(&self, build: &str) -> serde_json::Value {
        let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
        let out =
            command.args(["query", build, "-C"]).arg(&self.root).env("ROBIN_CACHE", &self.cache).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Compares the flags of every source in `builds` with tests/expected/<name>.txt, or writes that file if
    /// ROBIN_UPDATE_EXPECTED is set.
    pub fn check_flags(&self, name: &str, builds: &[&str]) {
        let mut found = String::from("# Written by the tests with ROBIN_UPDATE_EXPECTED=1.\n");
        for build in builds {
            let about = self.query(build);
            for (target, about) in about["targets"].as_object().unwrap() {
                for source in about["sources"].as_array().unwrap() {
                    // Robin passes this one or not by the system, and by how Clang is installed there.
                    let flags: Vec<&str> = (source["flags"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()))
                        .filter(|f| *f != "-no-canonical-prefixes")
                        .collect();
                    let path = source["path"].as_str().unwrap();
                    found += &format!("\n{build} {target} {}\n    {}\n", neutral(path), neutral(&flags.join(" ")));
                }
            }
        }
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/expected/{name}.txt"));
        if std::env::var_os("ROBIN_UPDATE_EXPECTED").is_some() {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            return fs::write(&file, found).unwrap();
        }
        let expected = fs::read_to_string(&file).unwrap_or_default().replace("\r\n", "\n");
        let blocks = |text: &str| text.split("\n\n").skip(1).map(|b| b.trim_end().to_string()).collect::<Vec<_>>();
        let (found, expected) = (blocks(&found), blocks(&expected));
        let new = found.iter().filter(|b| !expected.contains(b)).map(|b| format!("+ {b}\n"));
        let gone = expected.iter().filter(|b| !found.contains(b)).map(|b| format!("- {b}\n"));
        let differ: String = gone.chain(new).collect();
        assert!(
            differ.is_empty(),
            "the flags are not those of tests/expected/{name}.txt. If they are right, run the tests again with \
             ROBIN_UPDATE_EXPECTED=1 and commit the file.\n{differ}"
        );
    }

    /// Every file robin exports, by path under `.robin/out`.
    pub fn outputs(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        let out = self.root.join(".robin/out");
        files(&out)
            .into_iter()
            .map(|f| (f.strip_prefix(&out).unwrap().display().to_string().replace('\\', "/"), fs::read(f).unwrap()))
            .collect()
    }
}

/// `text` without what differs between versions of Clang and of Robin: hashes, and the number in Clang's own folder.
fn neutral(text: &str) -> String {
    let mut made = String::new();
    let mut rest = text;
    while let Some(at) = [".robin/gen/", "lib/clang/"].iter().filter_map(|m| Some(rest.find(m)? + m.len())).min() {
        made += &rest[..at];
        made += "*";
        rest = rest[at..].trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '.');
    }
    made + rest
}

/// Makes a repository of `dir`, and says what its commit is called.
pub fn commit(dir: &Path) -> String {
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(dir);
        let out = command.env("GIT_CONFIG_GLOBAL", dir.join("none")).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["rev-parse", "HEAD"])
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() && !path.is_symlink() { found.extend(files(&path)) } else { found.push(path) }
    }
    found.sort();
    found
}

pub fn copy(from: &Path, to: &Path) {
    for file in files(from) {
        let target = to.join(file.strip_prefix(from).unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&file, target).unwrap();
    }
}

fn root() -> PathBuf {
    std::env::var(root_variable()).unwrap_or("/usr".into()).into()
}

/// Where a program of the toolchain is.
pub fn program(name: &str) -> PathBuf {
    root().join("bin").join(name)
}

/// A copy of the toolchain, somewhere else.
pub fn copy_toolchain(to: &Path) {
    #[cfg(unix)]
    if gcc() {
        return copy_gcc(to);
    }
    let root = root();
    fs::create_dir_all(to.join("bin")).unwrap();
    for tool in programs() {
        let tool = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
        fs::copy(root.join("bin").join(&tool), to.join("bin").join(&tool)).unwrap();
    }
    let out = Command::new(program("clang++")).args(["--no-default-config", "-print-resource-dir"]).output().unwrap();
    let resources = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    copy(&resources.join("include"), &to.join("lib/clang").join(resources.file_name().unwrap()).join("include"));
    // Homebrew's has a C++ library of its own.
    for part in
        ["lib/c++", "include/c++", "share/libc++"].iter().filter(|p| root != Path::new("/usr") && root.join(p).is_dir())
    {
        copy(&root.join(part), &to.join(part));
    }
    // A release's programs look for their libraries beside them; a distribution's, where the system does.
    if root != Path::new("/usr") {
        for entry in fs::read_dir(root.join("lib")).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("lib") && (name.contains(".so") || name.ends_with(".dylib")) && entry.path().is_file() {
                fs::copy(entry.path(), to.join("lib").join(name)).unwrap();
            }
        }
    }
}

/// Copies a program that is about to be run. Another process does it: if this one had the copy open to write, whatever
/// another test starts at that moment would have it open too, and nobody can run a file that is being written.
#[cfg(unix)]
pub fn copy_program(from: &Path, to: &Path) {
    assert!(Command::new("cp").arg(from).arg(to).status().unwrap().success());
}

/// The driver looks for its other parts from the folder it is in itself, where links to them are enough.
#[cfg(unix)]
fn copy_gcc(to: &Path) {
    use std::os::unix::fs::symlink;
    fs::create_dir_all(to.join("bin")).unwrap();
    for name in programs() {
        let place = to.join("bin").join(&name);
        if [compiler(), archiver()].contains(&name) {
            copy_program(&program(&name), &place);
        } else {
            symlink(program(&name), place).unwrap();
        }
    }
    for entry in fs::read_dir(root()).unwrap().flatten().filter(|entry| entry.file_name() != "bin") {
        symlink(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}
