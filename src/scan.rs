//! What a source includes, provides and imports.
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
use crate::process::{Cmd, Done, run};
use crate::toolchain::Toolchain;
use crate::{Error, Result, fail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    /// Every file the compile reads as text, with its contents.
    pub deps: Vec<(String, Hash)>,
    /// The module it is the interface of; `a:b` for a partition.
    pub provides: Option<String>,
    pub requires: Vec<String>,
}

pub struct Scanner<'a> {
    pub toolchain: &'a Toolchain,
    pub files: &'a Files,
    pub cache: &'a Cache,
    pub root: &'a Path,
    /// A folder for files that last no longer than one scan.
    pub scratch: &'a Path,
}

/// A scan, and which files could have been found instead of the ones it read.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    scan: Scan,
    matters: Matters,
    candidates: Hash,
}

/// Which new files could change what a scan finds, by what the files it read say.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Matters {
    /// Those an include would reach by the same spelling.
    SameEnding,
    /// Those of the same name, since some include may go through `..`.
    SameName,
    /// All, since something asks `__has_include`.
    Any,
}

/// How many versions of a source's headers to remember.
const KEPT: usize = 16;

impl Scanner<'_> {
    /// What a scan of `source` compiled with `args` is stored under.
    pub fn key(&self, args: &[String], source: &str) -> Result<Hash> {
        let (id, own) = (self.toolchain.id.to_string(), self.files.hash(source)?.to_string());
        let mut parts: Vec<&[u8]> = vec![b"scan 1", source.as_bytes(), id.as_bytes(), own.as_bytes()];
        parts.extend(args.iter().map(|a| a.as_bytes()));
        Ok(Hash::of(&parts))
    }

    /// The stored scan that still holds, if there is one.
    pub fn known(&self, key: Hash, args: &[String]) -> Option<Scan> {
        let records: Vec<Record> = self.cache.get(Kind::Scans, key)?;
        let folders = include_folders(args);
        let holds = |r: &Record| {
            r.scan.deps.iter().all(|(path, hash)| self.files.hash(path).is_ok_and(|now| now == *hash))
                && self.candidates(&r.scan, r.matters, &folders) == r.candidates
        };
        records.into_iter().find(holds).map(|r| r.scan)
    }

    /// Scans `source` and stores the answer. Also returns the most memory it took.
    pub fn scan(&self, key: Hash, args: &[String], source: &str) -> Result<(Scan, u64)> {
        let (scan, peak) = self.run(args, source)?;
        let mut matters = Matters::SameEnding;
        for (path, _) in scan.deps.iter().filter(|(path, _)| is_project(path)) {
            let bytes = std::fs::read(self.root.join(path)).unwrap_or_default();
            let says = |word: &[u8]| bytes.windows(word.len()).any(|w| w == word);
            if says(b"__has_include") {
                matters = Matters::Any;
            } else if says(b"../") {
                matters = matters.max(Matters::SameName);
            }
        }
        let candidates = self.candidates(&scan, matters, &include_folders(args));
        let mut records: Vec<Record> = self.cache.get(Kind::Scans, key).unwrap_or_default();
        records.insert(0, Record { scan: scan.clone(), matters, candidates });
        records.truncate(KEPT);
        self.cache.put(Kind::Scans, key, &records)?;
        Ok((scan, peak))
    }

    fn run(&self, args: &[String], source: &str) -> Result<(Scan, u64)> {
        let depfile = self.scratch.join(format!("{}.d", self.cache.scratch_name()));
        let clang = self.toolchain.clang.display().to_string();
        let mut all: Vec<String> = ["-format=p1689", "--", &clang].map(String::from).into();
        all.extend(args.iter().cloned());
        all.extend(["-c", source, "-o", "x", "-MD", "-MT", "x", "-MF"].map(String::from));
        all.push(depfile.display().to_string());
        let program = self.toolchain.scan_deps.clone();
        let cmd = Cmd { program, args: all, cwd: self.root.into(), env: Default::default() };
        // Again, if a file it read was being saved at the time.
        let mut tries = 0;
        loop {
            let start = SystemTime::now();
            let done = run(&cmd, self.scratch)?;
            match self.read(source, &depfile, &done, start)? {
                Some(scan) => return Ok((scan, done.peak_bytes)),
                None if tries == 5 => fail!("the files {source} includes keep changing; build again"),
                None => tries += 1,
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// The scan `done` printed, or None if a file changed while it ran.
    fn read(&self, source: &str, depfile: &Path, done: &Done, start: SystemTime) -> Result<Option<Scan>> {
        let listed = std::fs::read_to_string(depfile);
        let _ = std::fs::remove_file(depfile);
        if !done.ok {
            fail!("cannot scan {source}:\n{}", String::from_utf8_lossy(&done.stderr).trim_end());
        }
        let listed = listed.map_err(|e| Error(format!("the scan of {source} listed no files: {e}")))?;
        let answer: P1689 = serde_json::from_slice(&done.stdout)
            .map_err(|e| Error(format!("cannot read the scan of {source}: {e}")))?;
        let rule = answer.rules.into_iter().next().unwrap_or_default();

        let mut deps = Vec::new();
        for path in parse_depfile(&listed) {
            let Some(hash) = self.files.hash_read(&path, start)? else {
                if self.files.is_known(&path) {
                    fail!("{path} changed during the build; build again");
                }
                return Ok(None);
            };
            deps.push((path, hash));
        }
        deps.sort();
        deps.dedup();
        let mut requires: Vec<String> = rule.requires.into_iter().map(|m| m.logical_name).collect();
        requires.sort();
        requires.dedup();
        let provides = rule.provides.into_iter().next().map(|m| m.logical_name);
        Ok(Some(Scan { deps, provides, requires }))
    }

    /// Stands for the files that share a name with one `scan` read, wherever its includes could have looked. If it
    /// changes, an include may now find another file.
    fn candidates(&self, scan: &Scan, matters: Matters, folders: &[String]) -> Hash {
        let mut dirs: BTreeSet<String> = folders.iter().filter(|d| is_project(d)).cloned().collect();
        for (path, _) in scan.deps.iter().filter(|(path, _)| is_project(path)) {
            dirs.insert(path.rsplit_once('/').map_or(".", |(dir, _)| dir).to_string());
        }
        let dirs: Vec<String> = dirs.iter().map(|d| files::join("", d).unwrap_or(".".into())).collect();
        let found = if matters == Matters::Any {
            self.files.under(&dirs)
        } else {
            let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for (path, _) in &scan.deps {
                by_name.entry(files::name(path)).or_default().push(path);
            }
            let names = by_name.keys().map(|n| n.to_string()).collect();
            let mut found = self.files.matching(&[".".into()], &names);
            // `dir/a/b.h` can only stand in for a file read as `<somewhere>/a/b.h`.
            found.retain(|file| {
                by_name[files::name(file)].iter().any(|read| {
                    matters == Matters::SameName
                        || dirs.iter().filter_map(|d| files::inside(file, d)).any(|rest| {
                            read.strip_suffix(rest).is_some_and(|start| start.is_empty() || start.ends_with('/'))
                        })
                })
            });
            found
        };
        Hash::of(&found.iter().map(|f| f.as_bytes()).collect::<Vec<_>>())
    }
}

/// Whether a path is the workspace's own, not a toolchain's or a generated one, which never change in place.
fn is_project(path: &str) -> bool {
    !path.starts_with(".robin/") && !Path::new(path).is_absolute()
}

/// The folders `args` search for headers.
fn include_folders(args: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if let Some(folder) = ["-isystem", "-iquote", "-idirafter", "-I"].iter().find_map(|f| arg.strip_prefix(f)) {
            let folder = if folder.is_empty() { args.next().cloned() } else { Some(folder.to_string()) };
            found.extend(folder);
        }
    }
    found
}

/// The parts Robin needs of the format clang-scan-deps writes.
#[derive(Deserialize)]
struct P1689 {
    rules: Vec<Rule>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Rule {
    provides: Vec<Module>,
    requires: Vec<Module>,
}

#[derive(Deserialize)]
struct Module {
    #[serde(rename = "logical-name")]
    logical_name: String,
}

/// Whether a source belongs to a named module, as its interface, a partition or an implementation. Told from the
/// first words of the source, since it decides flags the scan itself needs.
pub fn is_module_unit(text: &str) -> bool {
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    let word = |rest: &str| rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
    rest = skip_blank(rest);
    if rest[..word(rest)] == *"export" {
        rest = skip_blank(&rest["export".len()..]);
    }
    if rest[..word(rest)] != *"module" {
        return false;
    }
    rest = skip_blank(&rest["module".len()..]);
    rest.starts_with(|c: char| c == ';' || c == '_' || c.is_alphabetic())
}

/// Skips spaces, comments and preprocessor lines.
fn skip_blank(mut rest: &str) -> &str {
    loop {
        rest = rest.trim_start();
        if rest.starts_with("//") || rest.starts_with('#') {
            // To the end of the line, or of the lines a backslash joins to it.
            loop {
                let Some((line, more)) = rest.split_once('\n') else { return "" };
                rest = more;
                if !line.trim_end_matches('\r').ends_with('\\') {
                    break;
                }
            }
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, more)| more);
        } else {
            return rest;
        }
    }
}

/// The files a make-style depfile lists, with `/` separators. There may be several rules.
pub fn parse_depfile(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut path = String::new();
    // Whether the current rule's targets are behind us.
    let mut listing = false;
    let mut chars = text.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        let mut continued = false;
        match c {
            '\\' => match chars.peek() {
                Some(' ' | '#') => path.extend(chars.next()),
                Some('\n' | '\r') => {
                    chars.next_if_eq(&'\r');
                    chars.next_if_eq(&'\n');
                    continued = true;
                }
                _ => path.push('/'),
            },
            '$' if chars.peek() == Some(&'$') => path.extend(chars.next()),
            c if !c.is_whitespace() => path.push(c),
            _ => {}
        }
        if continued || c.is_whitespace() {
            let word = std::mem::take(&mut path);
            if listing && !word.is_empty() {
                found.push(word);
            } else if word.ends_with(':') {
                listing = true;
            }
        }
        if c == '\n' {
            listing = false;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{manifest, toolchain};
    use std::fs;
    use std::path::PathBuf;

    fn llvm() -> PathBuf {
        PathBuf::from(std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into()))
    }

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(files: &[(&str, &str)]) -> Fixture {
            let f = Fixture { dir: tempfile::tempdir().unwrap() };
            f.put("w/robin.toml", &format!("[toolchain.t]\nroot = {:?}\n", llvm()));
            fs::create_dir_all(f.root().join(".robin/tmp")).unwrap();
            files.iter().for_each(|(p, t)| f.put(&format!("w/{p}"), t));
            f
        }
        fn root(&self) -> PathBuf {
            self.dir.path().join("w")
        }
        fn put(&self, path: &str, text: &str) {
            let path = self.dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        /// Scans as a new run of Robin would.
        fn scan(&self, source: &str, flags: &[&str]) -> Result<(Scan, bool)> {
            let ws = manifest::load(&self.root())?;
            let cache = Cache::open(&self.dir.path().join("cache"))?;
            let files = Files::open(&ws.root, false);
            let toolchain = toolchain::open(&ws, "t", &files, &cache)?;
            let mut args = toolchain.base_flags.clone();
            args.push("-std=c++23".into());
            args.extend(flags.iter().map(|f| f.to_string()));
            let scratch = ws.root.join(".robin/tmp");
            let scanner =
                Scanner { toolchain: &toolchain, files: &files, cache: &cache, root: &ws.root, scratch: &scratch };
            let key = scanner.key(&args, source)?;
            match scanner.known(key, &args) {
                Some(scan) => Ok((scan, false)),
                None => Ok((scanner.scan(key, &args, source)?.0, true)),
            }
        }
    }

    /// The workspace's files. On a Mac, clang reads one of the SDK's too.
    fn deps(scan: &Scan) -> Vec<&str> {
        scan.deps.iter().map(|(p, _)| p.as_str()).filter(|p| is_project(p)).collect()
    }

    #[test]
    fn module_unit_detection() {
        for yes in [
            "export module a;",
            "module a;",
            "module a.b:c;",
            "  // c\nmodule;\n#include <x>\nexport module a:b;",
            "/* one */ export /* two */ module a;",
            "\u{feff}module a;",
            "#undef X\nmodule a;",
        ] {
            assert!(is_module_unit(yes), "{yes:?}");
        }
        for no in [
            "",
            "import a;",
            "int module;",
            "/* module a; */ int x;",
            "// module a;\nint x;",
            "export int x;",
            "module::x y;",
            "modules a;",
            "#define A \\\nmodule a;\nint x;",
        ] {
            assert!(!is_module_unit(no), "{no:?}");
        }
    }

    #[test]
    fn depfile_paths_with_spaces_hashes_and_backslashes() {
        let text = "x: a.cpp \\\n  with\\ space.h \\\r\n  h\\#sh.h d$$r.h src\\win\\x.h C:/abs/y.h\n";
        assert_eq!(parse_depfile(text), ["a.cpp", "with space.h", "h#sh.h", "d$r.h", "src/win/x.h", "C:/abs/y.h"]);
        assert!(parse_depfile("x:\n").is_empty());
        let several = "C:/out/a.o b.o: a.cpp \\\n  a.h\r\n\na.h:\n\n# env-dep:X=1\nC:/out/c.o: c.cpp\n";
        assert_eq!(parse_depfile(several), ["a.cpp", "a.h", "c.cpp"]);
    }

    #[test]
    fn scan_reports_provides_and_requires() {
        let f = Fixture::new(&[
            ("p.cppm", "module;\n#include \"h.h\"\nexport module m:p;\nimport other;\nexport import :q;\n"),
            ("i.cpp", "module m;\nimport other;\n"),
            ("h.h", "#pragma once\n"),
            ("src dir/é#.cpp", "#include \"h.h\"\nimport other;\n"),
            ("src dir/h.h", ""),
        ]);
        let (scan, ran) = f.scan("p.cppm", &[]).unwrap();
        assert!(ran);
        assert_eq!(scan.provides.as_deref(), Some("m:p"));
        assert_eq!(scan.requires, ["m:q", "other"]);
        assert_eq!(deps(&scan), ["h.h", "p.cppm"]);
        let (scan, _) = f.scan("i.cpp", &[]).unwrap();
        assert_eq!((scan.provides, scan.requires), (None, vec!["m".to_string(), "other".into()]));
        assert_eq!(deps(&f.scan("src dir/é#.cpp", &[]).unwrap().0), ["src dir/h.h", "src dir/é#.cpp"]);
    }

    #[test]
    fn second_scan_is_cached() {
        let f = Fixture::new(&[("a.cpp", "#include \"h.h\"\n"), ("h.h", "")]);
        let first = f.scan("a.cpp", &[]).unwrap();
        assert_eq!(f.scan("a.cpp", &[]).unwrap(), (first.0.clone(), false));
        assert!(f.scan("a.cpp", &["-DX"]).unwrap().1, "other flags");
        f.put("w/h.h", "import m;\n");
        let changed = f.scan("a.cpp", &[]).unwrap();
        assert!(changed.1 && changed.0.requires == ["m"]);
        f.put("w/h.h", "");
        assert_eq!(f.scan("a.cpp", &[]).unwrap(), (first.0, false), "both versions are kept");
    }

    #[test]
    fn new_header_earlier_on_the_path_rescans() {
        let f = Fixture::new(&[("a.cpp", "#include <sub/h.h>\n"), ("two/sub/h.h", ""), ("one/x", "")]);
        let flags = ["-Ione", "-Itwo"];
        assert_eq!(deps(&f.scan("a.cpp", &flags).unwrap().0), ["a.cpp", "two/sub/h.h"]);
        f.put("w/one/sub/h.h", "");
        let (scan, ran) = f.scan("a.cpp", &flags).unwrap();
        assert!(ran);
        assert_eq!(deps(&scan), ["a.cpp", "one/sub/h.h"]);
    }

    #[test]
    fn new_file_beside_an_includer_rescans() {
        let f = Fixture::new(&[("src/a.cpp", "#include \"h.h\"\n"), ("inc/h.h", "")]);
        assert_eq!(deps(&f.scan("src/a.cpp", &["-Iinc"]).unwrap().0), ["inc/h.h", "src/a.cpp"]);
        f.put("w/src/h.h", "");
        assert_eq!(deps(&f.scan("src/a.cpp", &["-Iinc"]).unwrap().0), ["src/a.cpp", "src/h.h"]);
    }

    #[test]
    fn new_file_named_in_has_include_rescans() {
        let text = "#if __has_include(<extra.h>)\nimport extra;\n#endif\n";
        let f = Fixture::new(&[("a.cpp", text), ("inc/x", "")]);
        assert!(f.scan("a.cpp", &["-Iinc"]).unwrap().0.requires.is_empty());
        assert!(!f.scan("a.cpp", &["-Iinc"]).unwrap().1);
        f.put("w/inc/extra.h", "");
        assert_eq!(f.scan("a.cpp", &["-Iinc"]).unwrap().0.requires, ["extra"]);
    }

    #[test]
    fn unrelated_new_file_does_not_rescan() {
        let f = Fixture::new(&[("a.cpp", "#include <h.h>\n"), ("inc/h.h", ""), ("elsewhere/x", "")]);
        f.scan("a.cpp", &["-Iinc"]).unwrap();
        f.put("w/inc/new.h", "");
        f.put("w/elsewhere/h.h", "");
        assert!(!f.scan("a.cpp", &["-Iinc"]).unwrap().1);
    }

    #[test]
    fn new_file_reached_through_dots_rescans() {
        let f = Fixture::new(&[("src/a.cpp", "#include \"../x/h.h\"\n"), ("inc/deep/y", ""), ("x/h.h", "")]);
        fs::remove_file(f.root().join("x/h.h")).unwrap();
        f.put("w/inc/x/h.h", "");
        assert!(f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
        assert!(!f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
        f.put("w/x/h.h", "");
        assert!(f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
    }

    #[test]
    fn scan_errors_show_what_clang_said() {
        let f = Fixture::new(&[("a.cpp", "#include \"gone.h\"\n")]);
        let e = f.scan("a.cpp", &[]).unwrap_err().to_string();
        assert!(e.contains("a.cpp") && e.contains("gone.h"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn old_clang_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new(&[("a.cpp", "")]);
        for tool in ["clang++", "clang-scan-deps", "llvm-ar"] {
            f.put(&format!("old/bin/{tool}"), "#!/bin/sh\necho 'clang version 22.0.0 (x)'\n");
            let path = f.dir.path().join("old/bin").join(tool);
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        f.put("w/robin.toml", "[toolchain.t]\nroot = \"../old\"\n");
        let e = f.scan("a.cpp", &[]).unwrap_err().to_string();
        assert!(e.contains("clang version 22.0.0") && e.contains("23.1") && e.contains("toolchain `t`"), "{e}");
    }
}
