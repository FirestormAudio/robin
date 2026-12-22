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

/// The compiler as a printed command shows it, after its folder.
pub const CLANG: &str = if cfg!(windows) { "clang++.exe " } else { "clang++ " };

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

    /// Every file robin exports, by path under `.robin/out`.
    pub fn outputs(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        let out = self.root.join(".robin/out");
        files(&out)
            .into_iter()
            .map(|f| (f.strip_prefix(&out).unwrap().display().to_string().replace('\\', "/"), fs::read(f).unwrap()))
            .collect()
    }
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

pub fn llvm(tool: &str) -> PathBuf {
    Path::new(&std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into())).join("bin").join(tool)
}

/// A copy of the toolchain, somewhere else.
pub fn copy_llvm(to: &Path) {
    let root = PathBuf::from(std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into()));
    fs::create_dir_all(to.join("bin")).unwrap();
    for tool in ["clang++", "clang-scan-deps", "llvm-ar"] {
        let tool = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
        fs::copy(root.join("bin").join(&tool), to.join("bin").join(&tool)).unwrap();
    }
    let out = Command::new(llvm("clang++")).args(["--no-default-config", "-print-resource-dir"]).output().unwrap();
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

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}
