//! Gets the dependencies a workspace pins by content, and keeps `.robin/fetch/<name>` as they are.
use crate::budget::Claims;
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
use crate::layout;
use crate::manifest::Fetch;
use crate::process::{Cmd, Done, Long, find_program, run};
use crate::{Error, Result, fail};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

pub struct Fetcher<'a> {
    root: &'a Path,
    cache: &'a Cache,
    files: Files,
    /// What to do before anything is fetched that is not here yet.
    before: &'a dyn Fn() -> Result<()>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Item {
    blob: Hash,
    executable: bool,
}

/// How many seconds a server may stay silent.
fn patience() -> Result<u32> {
    let Some(set) = std::env::var_os("ROBIN_FETCH_TIMEOUT") else { return Ok(60) };
    let seconds = set.to_str().and_then(|text| text.parse().ok()).filter(|seconds| *seconds > 0);
    seconds.ok_or_else(|| Error("ROBIN_FETCH_TIMEOUT must be a number of seconds".into()))
}

/// Runs Git with these arguments.
type Git<'a> = dyn Fn(&[&str]) -> Result<Done> + 'a;

/// How many files a dependency's links may stand for. Folders that link to each other could make any number.
const MOST_COPIES: usize = 100_000;

fn broken(e: impl std::fmt::Display) -> Error {
    Error(format!("the archive is damaged: {e}"))
}

/// Every file by its path.
type Tree = BTreeMap<String, Item>;

/// Files and links as they were packed; a link by where it leads, from the top.
#[derive(Default)]
struct Packed {
    files: Tree,
    links: BTreeMap<String, String>,
}

impl<'a> Fetcher<'a> {
    /// With `rehash`, it reads every file again to see whether it is as it should be.
    pub fn new(root: &'a Path, cache: &'a Cache, rehash: bool, before: &'a dyn Fn() -> Result<()>) -> Fetcher<'a> {
        Fetcher { root, cache, files: Files::open(root, rehash), before }
    }

    /// Makes the dependency's folder what the manifest says it is.
    pub fn fetch(&self, name: &str, what: &Fetch) -> Result<()> {
        let (kind, id) = match (&what.commit, &what.sha256) {
            (Some(commit), _) if what.submodules => ("git with submodules", commit),
            (Some(commit), _) => ("git", commit),
            (None, sha256) => ("archive", sha256.as_ref().expect("checked on loading")),
        };
        let key = Hash::of(&[b"fetch 2", kind.as_bytes(), id.as_bytes()]);
        // Says what we last put in the folder. If that is what is wanted, any difference is someone's edit.
        let record = self.root.join(layout::FETCHED).join(name);
        layout::used(&record);
        let was = std::fs::read_to_string(&record).is_ok_and(|was| was == key.to_string());
        let was = was && self.root.join(layout::fetch(name)).is_dir();
        let claims = Claims::new(self.cache);
        let place = || -> Result<bool> {
            let known = self.cache.get::<Tree>(Kind::Actions, key);
            let Some(tree) = known else { return Ok(false) };
            let Some((changed, extra)) = self.place(name, &tree)? else { return Ok(false) };
            let some = |files: &[String]| match files {
                [first, rest @ ..] if was => {
                    let more = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
                    Some(format!("{first}{more}"))
                }
                _ => None,
            };
            if let Some(files) = some(&changed) {
                eprintln!("warning: {files} had been changed, and is as fetched again");
            }
            if let Some(files) = some(&extra) {
                eprintln!("removed {files}, which `{name}` does not have");
            }
            Ok(true)
        };
        let (mut waiting, mut begun) = (false, false);
        while !place()? {
            if !begun {
                (self.before)()?;
                begun = true;
            }
            let Some(_claim) = claims.try_claim(key)? else {
                if !waiting {
                    eprintln!("waiting for another Robin to fetch {name}");
                    waiting = true;
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            // Someone else may have fetched it before we had the claim.
            if place()? {
                break;
            }
            eprintln!("fetching {name}");
            let scratch = format!("{}/{}", layout::TMP, self.cache.scratch_name());
            let folder = self.root.join(&scratch);
            std::fs::create_dir_all(&folder).map_err(|e| Error(format!("cannot create {scratch}: {e}")))?;
            let tree = self.get(what, &folder).map_err(|e| Error(format!("cannot fetch `{name}`: {e}")));
            let _ = std::fs::remove_dir_all(&folder);
            self.cache.put(Kind::Actions, key, &tree?)?;
        }
        if !was {
            let aside = self.root.join(layout::TMP).join(self.cache.scratch_name());
            files::write_whole(&record, key.to_string().as_bytes(), &aside)?;
        }
        Ok(())
    }

    /// Keeps the hashes of the files it looked at for the next run.
    pub fn save(&self) -> Result<()> {
        self.files.save(&self.root.join(format!("{}/{}", layout::TMP, self.cache.scratch_name())), false)
    }

    fn get(&self, what: &Fetch, scratch: &Path) -> Result<Tree> {
        if let (Some(url), Some(commit)) = (&what.git, &what.commit) {
            return self.clone_git(url, commit, what.submodules, scratch)?.resolve();
        }
        let (Some(url), Some(wanted)) = (&what.url, &what.sha256) else { fail!("it says neither `git` nor `url`") };
        let file = scratch.join("archive");
        let args = ["-fsSL", "--retry", "2", "--proto", "=https,http,file", "--proto-redir", "=https,http", "-o"];
        let mut args: Vec<String> = args.map(String::from).into();
        let limits = [("--connect-timeout", patience()?), ("--speed-limit", 1), ("--speed-time", patience()?)];
        args.splice(0..0, limits.into_iter().flat_map(|(name, value)| [name.to_string(), value.to_string()]));
        args.extend([file.display().to_string(), "--url".into(), url.clone()]);
        let done = self.run("curl", args, scratch)?;
        if !done.ok {
            fail!("{url}: {}", said(&done));
        }
        let bytes = std::fs::read(&file).map_err(|e| Error(format!("{url}: {e}")))?;
        let found: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if found != wanted.to_lowercase() {
            fail!("{url} has the SHA-256 {found}, not {wanted}");
        }
        self.unpack(&bytes, scratch)?.without_top_folder()?.resolve()
    }

    fn clone_git(&self, url: &str, commit: &str, submodules: bool, scratch: &Path) -> Result<Packed> {
        let patient = format!("http.lowSpeedTime={}", patience()?);
        // Settings of the user's could change the files.
        let git = |args: &[&str]| {
            let fixed = [
                "-c",
                "http.lowSpeedLimit=1",
                "-c",
                &patient,
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.eol=lf",
                "-c",
                "core.symlinks=false",
                "-c",
                "core.hooksPath=/dev/null",
            ];
            self.run("git", fixed.iter().chain(args).map(|a| a.to_string()).collect(), scratch)
        };
        let must = |done: Done| if done.ok { Ok(()) } else { Err(Error(format!("{url}: {}", said(&done)))) };
        must(git(&["init", "-q", "tree"])?)?;
        // A path is relative to the workspace.
        let path = self.root.join(url);
        let from = if path.exists() { path.display().to_string() } else { url.to_string() };
        let in_tree = |args: &[&str]| git(&[&["-C", "tree"], args].concat());
        if !in_tree(&["fetch", "-q", "--no-tags", "--depth", "1", "--", &from, commit])?.ok {
            // Some servers give out branches and tags only.
            must(in_tree(&["fetch", "-q", "--", &from, "+refs/*:refs/fetched/*"])?)?;
        }
        must(in_tree(&["checkout", "-q", "--detach", commit])?)?;
        let head = in_tree(&["rev-parse", "HEAD"])?;
        if String::from_utf8_lossy(&head.stdout).trim() != commit.to_lowercase() {
            fail!("{url}: {commit} is not a commit");
        }
        if submodules {
            // Theirs are often given from where the repository is.
            must(in_tree(&["remote", "add", "origin", &from])?)?;
            let update = ["submodule", "--quiet", "update", "--init", "--recursive"];
            if !in_tree(&[&update[..], &["--depth", "1"]].concat())?.ok {
                must(in_tree(&update)?)?;
            }
        }
        let mut packed = Packed::default();
        self.collect(&git, &scratch.join("tree"), "", submodules, &mut packed)?;
        Ok(packed)
    }

    /// Stores the files that Git has checked out in `folder`, a path within the repository. What each of them is comes
    /// from Git, since not every system can show it.
    fn collect(&self, git: &Git, tree: &Path, folder: &str, submodules: bool, packed: &mut Packed) -> Result<()> {
        let at = tree.join(folder);
        let at = at.to_str().ok_or_else(|| Error(format!("{} is not Unicode", at.display())))?;
        let done = git(&["-C", at, "ls-files", "-s", "-z"])?;
        if !done.ok {
            fail!("cannot list its files: {}", said(&done));
        }
        for entry in done.stdout.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            let Ok(entry) = std::str::from_utf8(entry) else {
                fail!("{} has a name that is not Unicode", String::from_utf8_lossy(entry))
            };
            let Some((about, name)) = entry.split_once('\t') else { fail!("cannot read what Git says: {entry}") };
            let path = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
            let file = tree.join(&path);
            match about.split(' ').next().unwrap_or_default() {
                // One that is not to be checked out has no files.
                "160000" if submodules && file.join(".git").exists() => self.collect(git, tree, &path, true, packed)?,
                "160000" => {}
                // With `core.symlinks` off, a link is a file that says where it leads.
                "120000" => {
                    let to = std::fs::read(&file).map_err(|e| Error(format!("cannot read {path}: {e}")))?;
                    packed.link(path, &String::from_utf8_lossy(&to))?;
                }
                mode => {
                    let item = Item { blob: self.cache.put_file(&file)?, executable: mode == "100755" };
                    packed.files.insert(path, item);
                }
            }
        }
        Ok(())
    }

    /// Stores the files of an archive.
    fn unpack(&self, bytes: &[u8], scratch: &Path) -> Result<Packed> {
        if bytes.starts_with(b"PK\x03\x04") {
            return self.unzip(bytes, scratch);
        }
        let unpacked: Box<dyn Read> = if bytes.starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(bytes))
        } else if bytes.starts_with(b"\xfd7zXZ\0") {
            Box::new(lzma_rust2::XzReader::new(bytes, true))
        } else if bytes.get(257..262) == Some(b"ustar") {
            Box::new(bytes)
        } else {
            fail!("this is not a .tar, .tar.gz, .tar.xz or .zip archive");
        };
        let mut packed = Packed::default();
        for entry in tar::Archive::new(unpacked).entries().map_err(broken)? {
            let mut entry = entry.map_err(broken)?;
            let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            let kind = entry.header().entry_type();
            if kind.is_dir() || kind.is_pax_global_extensions() {
                continue;
            }
            let path = inside("", &name)?;
            if kind.is_symlink() || kind.is_hard_link() {
                let to = entry.link_name_bytes().unwrap_or_default();
                let to = String::from_utf8_lossy(&to).into_owned();
                if kind.is_symlink() {
                    packed.link(path, &to)?;
                    continue;
                }
                // The other file is named from the top, and comes first.
                let to = inside("", &to)?;
                if let Some(item) = packed.files.get(&to).cloned() {
                    packed.files.insert(path, item);
                } else {
                    packed.links.insert(path, to);
                }
            } else if kind.is_file() || kind.is_contiguous() {
                let executable = entry.header().mode().is_ok_and(|mode| mode & 0o100 != 0);
                let item = Item { blob: self.keep(&mut entry, &name, scratch)?, executable };
                packed.files.insert(path, item);
            } else {
                fail!("the archive has {name}, which is no file, folder or link");
            }
        }
        Ok(packed)
    }

    fn unzip(&self, bytes: &[u8], scratch: &Path) -> Result<Packed> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(broken)?;
        let mut packed = Packed::default();
        for number in 0..archive.len() {
            let mut entry = archive.by_index(number).map_err(broken)?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().map_err(broken)?.into_owned();
            let path = inside("", &name)?;
            if entry.is_symlink() {
                let mut to = String::new();
                entry.read_to_string(&mut to).map_err(broken)?;
                packed.link(path, &to)?;
                continue;
            }
            let executable = entry.unix_mode().is_some_and(|mode| mode & 0o100 != 0);
            let item = Item { blob: self.keep(&mut entry, &name, scratch)?, executable };
            packed.files.insert(path, item);
        }
        Ok(packed)
    }

    /// Stores the contents of an archive's file `name`.
    fn keep(&self, entry: &mut impl Read, name: &str, scratch: &Path) -> Result<Hash> {
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents).map_err(broken)?;
        let aside = scratch.join("file");
        std::fs::write(&aside, &contents).map_err(|e| Error(format!("cannot unpack {name}: {e}")))?;
        self.cache.put_file(&aside)
    }

    /// Makes the dependency's folder hold `tree` and nothing else. Returns the files that were not so, and those it
    /// removed. None if the cache has lost any of it.
    fn place(&self, name: &str, tree: &Tree) -> Result<Option<(Vec<String>, Vec<String>)>> {
        let folder = layout::fetch(name);
        let scratch = self.root.join(layout::TMP);
        std::fs::create_dir_all(&scratch).map_err(|e| Error(format!("cannot create .robin/tmp: {e}")))?;
        let mut extra: BTreeSet<String> = BTreeSet::new();
        // The folders it needs, by which others are found.
        let above = |path: &str| path.match_indices('/').map(|(at, _)| path[..at].to_string()).collect::<Vec<_>>();
        let needed: BTreeSet<String> = tree.keys().flat_map(|path| above(&format!("{folder}/{path}"))).collect();
        let mut folders = Vec::new();
        let mut pending = vec![folder.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(self.root.join(&dir)).into_iter().flatten().flatten() {
                let path = format!("{dir}/{}", entry.file_name().display());
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                if is_folder {
                    folders.extend(Some(path.clone()).filter(|path| !needed.contains(path)));
                    pending.push(path);
                } else {
                    extra.insert(path);
                }
            }
        }
        let wanted: BTreeSet<String> = tree.keys().map(|path| format!("{folder}/{path}")).collect();
        // These go first, since a file can be where a folder is needed, and the other way round. Another Robin may be
        // doing the same.
        let gone = |done: std::io::Result<()>, path: &str| match done {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error(format!("cannot remove {path}: {e}"))),
            _ => Ok(()),
        };
        let mut changed = Vec::new();
        let removed: Vec<String> = extra.difference(&wanted).cloned().collect();
        for path in &removed {
            gone(std::fs::remove_file(self.root.join(path)), path)?;
        }
        // The inner ones were found after those around them.
        for path in folders.iter().rev() {
            gone(std::fs::remove_dir(self.root.join(path)), path)?;
        }
        for (path, item) in tree {
            let path = format!("{folder}/{path}");
            let there = extra.contains(&path);
            let to = self.root.join(&path);
            if there && self.files.hash(&path).is_ok_and(|hash| hash == item.blob) {
                // This counts as a use of the stored copy, which other checkouts and a later cleanup here need.
                self.cache.has(item.blob);
                if files::is_executable(&to, item.executable) == item.executable {
                    continue;
                }
                // It is made again below, with the right permissions.
                let _ = std::fs::remove_file(&to);
            }
            self.files.forget(&path);
            changed.push(path);
            if !self.cache.copy_out(item.blob, &to, &scratch)? {
                return Ok(None);
            }
            if item.executable {
                files::make_executable(&to)?;
            }
        }
        Ok(Some((changed, removed)))
    }

    fn run(&self, program: &str, args: Vec<String>, cwd: &Path) -> Result<Done> {
        // These need the user's own settings, such as proxies and keys, but not those of a repository we may be in.
        let own = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "PATH"];
        let mut env: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, _)| !own.contains(&name.as_str()))
            .collect();
        env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        let Some(path) = find_program(program) else { fail!("there is no `{program}` on PATH, which this needs") };
        run(&Cmd { program: path, args, cwd: cwd.into(), env, long: Long::Direct }, cwd)
    }
}

impl Packed {
    /// Adds a link that leads from its own folder to `to`.
    fn link(&mut self, path: String, to: &str) -> Result<()> {
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let to = inside(dir, to).map_err(|e| Error(format!("the link {path}: {e}")))?;
        self.links.insert(path, to);
        Ok(())
    }

    /// Leaves out the one folder that everything is in, as archives of releases have it.
    fn without_top_folder(self) -> Result<Packed> {
        let paths = || self.files.keys().chain(self.links.keys());
        let top = paths().next().and_then(|p| p.split_once('/')).map(|(top, _)| format!("{top}/"));
        let Some(top) = top.filter(|top| paths().all(|p| p.starts_with(top.as_str()))) else { return Ok(self) };
        let files = self.files.into_iter().map(|(path, item)| (path[top.len()..].to_string(), item)).collect();
        let mut links = BTreeMap::new();
        for (path, to) in self.links {
            let path = path[top.len()..].to_string();
            let to = match to.strip_prefix(&top) {
                Some(to) => to.to_string(),
                None if top.strip_suffix('/') == Some(&to) => ".".into(),
                None => fail!("the link {path}: `{to}` is outside of the dependency"),
            };
            links.insert(path, to);
        }
        Ok(Packed { files, links })
    }

    /// Puts copies in the place of links, since not every system has those. One that leads nowhere is left out.
    fn resolve(self) -> Result<Tree> {
        let links = self.links;
        let mut tree = self.files;
        let most = tree.len() + MOST_COPIES;
        // A link may lead to another, or into a folder that is one. Each round goes one further.
        for _ in 0..40 {
            let before = tree.len();
            for (path, to) in &links {
                let under = format!("{to}/");
                let copies: Vec<(String, Item)> = if let Some(item) = tree.get(to) {
                    vec![(path.clone(), item.clone())]
                } else if path.starts_with(&under) || to == "." {
                    // Its own folder, without end.
                    vec![]
                } else {
                    let files = tree.range(under.clone()..).take_while(|(p, _)| p.starts_with(&under));
                    files.map(|(p, item)| (format!("{path}/{}", &p[under.len()..]), item.clone())).collect()
                };
                for (path, item) in copies {
                    tree.entry(path).or_insert(item);
                }
                if tree.len() > most {
                    fail!("its links stand for more than {MOST_COPIES} files; do they lead into each other?");
                }
            }
            if tree.len() == before {
                break;
            }
        }
        Ok(tree)
    }
}

/// `path` as seen from `dir`, which must stay within the dependency.
fn inside(dir: &str, path: &str) -> Result<String> {
    let path = path.replace('\\', "/");
    let absolute = path.starts_with('/') || path.contains(':');
    match files::join(dir, &path).filter(|_| !absolute && !path.starts_with('{')) {
        Some(inside) => Ok(inside),
        None => fail!("`{path}` is outside of the dependency"),
    }
}

fn said(done: &Done) -> String {
    let said = String::from_utf8_lossy(&done.stderr).trim().to_string();
    if said.is_empty() { done.status.clone() } else { said }
}
