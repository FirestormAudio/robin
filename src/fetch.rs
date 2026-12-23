//! Gets the dependencies a workspace pins by content, and keeps `.robin/fetch/<name>` as they are.
use crate::budget::Claims;
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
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
}

/// Where the workspace has the files of dependency `name`.
pub fn folder(name: &str) -> String {
    format!(".robin/fetch/{name}")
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

/// Every file by its path.
type Tree = BTreeMap<String, Item>;

/// Files and links as they were packed; a link by where it leads.
#[derive(Default)]
struct Packed {
    files: Tree,
    links: BTreeMap<String, String>,
}

impl<'a> Fetcher<'a> {
    pub fn new(root: &'a Path, cache: &'a Cache) -> Fetcher<'a> {
        Fetcher { root, cache, files: Files::open(root, false) }
    }

    /// Makes the dependency's folder what the manifest says it is.
    pub fn fetch(&self, name: &str, what: &Fetch) -> Result<()> {
        let id = what.commit.as_ref().or(what.sha256.as_ref()).expect("checked on loading");
        let key = Hash::of(&[b"fetch 1", id.as_bytes()]);
        let claims = Claims::new(self.cache);
        let place = || -> Result<bool> {
            let known = self.cache.get::<Tree>(Kind::Actions, key);
            known.map_or(Ok(false), |tree| self.place(name, &tree))
        };
        let mut waiting = false;
        while !place()? {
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
            let scratch = format!(".robin/tmp/{}", self.cache.scratch_name());
            let folder = self.root.join(&scratch);
            std::fs::create_dir_all(&folder).map_err(|e| Error(format!("cannot create {scratch}: {e}")))?;
            let tree = self.get(what, &folder).map_err(|e| Error(format!("cannot fetch `{name}`: {e}")));
            let _ = std::fs::remove_dir_all(&folder);
            self.cache.put(Kind::Actions, key, &tree?)?;
        }
        Ok(())
    }

    /// Keeps the hashes of the files it looked at for the next run.
    pub fn save(&self) -> Result<()> {
        self.files.save(&self.root.join(format!(".robin/tmp/{}", self.cache.scratch_name())))
    }

    fn get(&self, what: &Fetch, scratch: &Path) -> Result<Tree> {
        if let (Some(url), Some(commit)) = (&what.git, &what.commit) {
            return self.clone_git(url, commit, scratch)?.resolve();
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
        self.unpack(&bytes, scratch)?.without_top_folder().resolve()
    }

    fn clone_git(&self, url: &str, commit: &str, scratch: &Path) -> Result<Packed> {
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
        self.collect(&scratch.join("tree"))
    }

    /// Stores everything in the checked out folder `dir`, but for Git's own folder.
    fn collect(&self, dir: &Path) -> Result<Packed> {
        let mut packed = Packed::default();
        let mut pending = vec![String::new()];
        while let Some(folder) = pending.pop() {
            let failed = |e| Error(format!("cannot list {folder}: {e}"));
            for entry in std::fs::read_dir(dir.join(&folder)).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { fail!("{} has a name that is not Unicode", name.display()) };
                let path = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
                let kind = entry.file_type().map_err(failed)?;
                if path == ".git" {
                } else if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_symlink() {
                    let to = std::fs::read_link(entry.path()).map_err(failed)?;
                    packed.links.insert(path, to.display().to_string().replace('\\', "/"));
                } else {
                    let executable = is_executable(&entry.path());
                    packed.files.insert(path, Item { blob: self.cache.put_file(&entry.path())?, executable });
                }
            }
        }
        Ok(packed)
    }

    /// Stores the files of a tar archive, which may be packed with gzip.
    fn unpack(&self, bytes: &[u8], scratch: &Path) -> Result<Packed> {
        let unpacked: Box<dyn Read> = if bytes.starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(bytes))
        } else if bytes.get(257..262) == Some(b"ustar") {
            Box::new(bytes)
        } else {
            fail!("this is not a .tar or .tar.gz archive");
        };
        let broken = |e| Error(format!("the archive is damaged: {e}"));
        let mut packed = Packed::default();
        let aside = scratch.join("file");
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
                // A hard link's is a path in the archive, and a symbolic link's is from where the link is.
                let to = if kind.is_symlink() { to } else { up(&path, &inside("", &to)?) };
                packed.links.insert(path, to);
            } else if kind.is_file() || kind.is_contiguous() {
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents).map_err(broken)?;
                std::fs::write(&aside, &contents).map_err(|e| Error(format!("cannot unpack {name}: {e}")))?;
                let executable = entry.header().mode().is_ok_and(|mode| mode & 0o100 != 0);
                packed.files.insert(path, Item { blob: self.cache.put_file(&aside)?, executable });
            } else {
                fail!("the archive has {name}, which is no file, folder or link");
            }
        }
        Ok(packed)
    }

    /// Makes the dependency's folder hold `tree` and nothing else. False if the cache has lost any of it.
    fn place(&self, name: &str, tree: &Tree) -> Result<bool> {
        let folder = folder(name);
        let scratch = self.root.join(".robin/tmp");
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
        for path in extra.difference(&wanted) {
            gone(std::fs::remove_file(self.root.join(path)), path)?;
        }
        // The inner ones were found after those around them.
        for path in folders.iter().rev() {
            gone(std::fs::remove_dir(self.root.join(path)), path)?;
        }
        for (path, item) in tree {
            let path = format!("{folder}/{path}");
            let there = extra.contains(&path);
            if there && self.files.hash(&path).is_ok_and(|hash| hash == item.blob) {
                continue;
            }
            self.files.forget(&path);
            let to = self.root.join(&path);
            if !self.cache.copy_out(item.blob, &to, &scratch)? {
                return Ok(false);
            }
            if item.executable {
                files::make_executable(&to)?;
            }
        }
        Ok(true)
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
    /// Leaves out the one folder that everything is in, as archives of releases have it.
    fn without_top_folder(self) -> Packed {
        let paths = || self.files.keys().chain(self.links.keys());
        let top = paths().next().and_then(|p| p.split_once('/')).map(|(top, _)| format!("{top}/"));
        let Some(top) = top.filter(|top| paths().all(|p| p.starts_with(top.as_str()))) else { return self };
        fn cut<T>(map: BTreeMap<String, T>, top: &str) -> BTreeMap<String, T> {
            map.into_iter().map(|(path, value)| (path[top.len()..].to_string(), value)).collect()
        }
        Packed { files: cut(self.files, &top), links: cut(self.links, &top) }
    }

    /// Puts copies in the place of links, since not every system has those. One that leads nowhere is left out.
    fn resolve(self) -> Result<Tree> {
        let mut links = BTreeMap::new();
        for (path, to) in self.links {
            let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
            let to = inside(dir, &to).map_err(|e| Error(format!("the link {path}: {e}")))?;
            links.insert(path, to);
        }
        let mut tree = self.files;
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

/// `to` as a link at `path` would name it.
fn up(path: &str, to: &str) -> String {
    format!("{}{to}", "../".repeat(path.matches('/').count()))
}

fn said(done: &Done) -> String {
    let said = String::from_utf8_lossy(&done.stderr).trim().to_string();
    if said.is_empty() { done.status.clone() } else { said }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o100 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &Path) -> bool {
    false
}
