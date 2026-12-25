//! Finds a toolchain and gives it a path that is the same in every checkout.
use crate::cache::{Cache, Kind};
use crate::compiler::{Compiler, Opening};
use crate::files::{Files, Hash};
use crate::manifest::{CompilerName, Folder, Workspace};
use crate::process::{Cmd, Long, run};
use crate::resolve::{expand, link};
use crate::{Error, Result, fail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Toolchain {
    pub name: String,
    pub compiler: Compiler,
    /// What the compiler is, wherever it is installed.
    pub id: Hash,
    /// The compiler, by way of the workspace's own link if possible.
    pub cxx: PathBuf,
    /// The program that scans, which can be the compiler itself.
    pub scanner: PathBuf,
    pub ar: PathBuf,
    /// Given to every compile.
    pub base_flags: Vec<String>,
    /// What its programs get in their environment.
    pub env: BTreeMap<String, String>,
}

pub fn open(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let in_toolchain = |e: Error| Error(format!("toolchain `{name}`: {e}"));
    open_named(ws, name, files, cache).map_err(in_toolchain)
}

fn open_named(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let spec = &ws.toolchains[name];
    let find = |folder: &Folder| real(&folder.find(&ws.root, |name| std::env::var_os(name).map(PathBuf::from))?);
    let root = find(&spec.root)?;
    make_link(&ws.root.join(link(name, "root")), &root)?;
    for (other, folder) in &spec.links {
        make_link(&ws.root.join(link(name, other)), &find(folder)?)?;
    }

    let compiler = match spec.compiler {
        CompilerName::Clang => Compiler::Clang,
        CompilerName::Gcc { .. } => Compiler::Gcc,
    };
    compiler.open(&Opening { ws, name, root: &root, files, cache })
}

/// The flags that a toolchain's part of the manifest gives every compile.
pub(crate) fn chosen_flags(ws: &Workspace, name: &str, cache: &Cache) -> Result<Vec<String>> {
    let spec = &ws.toolchains[name];
    let mut flags = Vec::new();
    let folder = |text: &str| expand(text, |n| (n == "root" || spec.links.contains_key(n)).then(|| link(name, n)));
    match spec.sysroot.as_deref() {
        None => {}
        // Only a Mac has one, so a manifest can ask for it whatever the system.
        Some("xcrun") if !cfg!(target_os = "macos") => {}
        Some("xcrun") => {
            flags.extend(["-isysroot".to_string(), xcrun(&["--sdk", "macosx", "--show-sdk-path"], &ws.root, cache)?])
        }
        Some(path) => flags.push(format!("--sysroot={}", folder(path)?)),
    }
    for flag in &spec.flags {
        flags.push(folder(flag)?);
    }
    Ok(flags)
}

/// What stands for the Xcode in use and its version, if that can be told without asking it.
fn xcode(chosen: Option<&Path>) -> Option<Hash> {
    let chosen = match chosen {
        Some(chosen) => chosen.to_path_buf(),
        None => std::fs::read_link("/var/db/xcode_select_link").ok()?,
    };
    // An update puts another SDK there. The second is for the command line tools alone.
    let folders = ["Platforms/MacOSX.platform/Developer/SDKs", "SDKs"];
    let modified = |folder| std::fs::metadata(chosen.join(folder)).and_then(|about| about.modified()).ok();
    let modified = folders.into_iter().find_map(modified)?;
    Some(Hash::of(&[b"xcode", text(&chosen).ok()?.as_bytes(), format!("{modified:?}").as_bytes()]))
}

/// Asks where something of Xcode's is. Starting `xcrun` takes long, so the answer is kept for the next build.
pub(crate) fn xcrun(question: &[&str], cwd: &Path, cache: &Cache) -> Result<String> {
    let chosen = std::env::var_os("DEVELOPER_DIR").map(PathBuf::from);
    let Some(id) = xcode(chosen.as_deref()) else { return ask_xcrun(question, cwd) };
    let key = Hash::of(&[b"xcrun 1", id.to_string().as_bytes(), question.join(" ").as_bytes()]);
    if let Some(path) = cache.get::<String>(Kind::Actions, key).filter(|path| Path::new(path).exists()) {
        return Ok(path);
    }
    let path = ask_xcrun(question, cwd)?;
    cache.put(Kind::Actions, key, &path)?;
    Ok(path)
}

fn ask_xcrun(question: &[&str], cwd: &Path) -> Result<String> {
    let args = question.iter().map(|a| a.to_string()).collect();
    let mut env = std::collections::BTreeMap::new();
    env.extend(std::env::var("DEVELOPER_DIR").ok().map(|dir| ("DEVELOPER_DIR".to_string(), dir)));
    let cmd = Cmd { program: "/usr/bin/xcrun".into(), args, cwd: cwd.into(), env, long: Long::Direct };
    let done = run(&cmd, cwd)?;
    let path = String::from_utf8_lossy(&done.stdout).trim().to_string();
    if !done.ok || path.is_empty() {
        fail!("xcrun {} found nothing: {}", question.join(" "), String::from_utf8_lossy(&done.stderr));
    }
    Ok(path)
}

pub(crate) fn text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error(format!("{} is not valid Unicode", path.display())))
}

pub(crate) fn real(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(crate::files::plain(path)),
        Err(e) => fail!("cannot open {}: {e}", path.display()),
    }
}

/// The path of `file` by way of the workspace's own link to toolchain `name`, so that every checkout sees the same one.
/// The real path, if it is not in there.
pub(crate) fn by_link(name: &str, file: &Path, root: &Path) -> Result<String> {
    let (home, file) = (link(name, "root"), real(file)?);
    let path = match file.strip_prefix(real(&root.join(&home))?) {
        Ok(inside) => format!("{home}/{}", text(inside)?),
        Err(_) => text(&file)?.to_string(),
    };
    Ok(path.replace('\\', "/"))
}

/// The path of `program` in the toolchain's `bin` by way of the workspace's link. A compiler looks for its other parts
/// beside itself. Started by that path, and told not to resolve it, it names them by the link too, which is the same in
/// every checkout. None if `bin` only has a link to some other folder: then a compiler has to resolve it to find
/// anything. Windows cannot tell a program another path than its own.
pub(crate) fn linked_program(name: &str, root: &Path, program: &str) -> Result<Option<PathBuf>> {
    let bin = root.join("bin");
    let is_there = cfg!(unix) && real(&bin.join(program))?.parent() == Some(real(&bin)?.as_path());
    Ok(is_there.then(|| format!("{}/bin/{program}", link(name, "root")).into()))
}

/// The libraries in `folders` that `programs` load and whose names start with one of `names`. A distribution's compilers
/// and linkers are small programs around shared libraries, so those are part of what they are; but it can have several
/// versions installed side by side.
pub(crate) fn libraries(names: &[&str], folders: &[PathBuf], programs: &[PathBuf]) -> Vec<PathBuf> {
    let is_library = |n: &str| names.iter().any(|l| n.starts_with(l)) && (n.contains(".so") || n.ends_with(".dylib"));
    // One of them is often a link to the other.
    let mut folders: Vec<PathBuf> = folders.iter().filter_map(|folder| real(folder).ok()).collect();
    folders.dedup();
    let mut all: Vec<(String, PathBuf)> = Vec::new();
    for entry in folders.iter().flat_map(std::fs::read_dir).flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_library(&name) && entry.path().is_file() {
            all.push((name, entry.path()));
        }
    }
    // A program names each library it loads. A large one has most of them inside, and is not worth searching.
    let small = |p: &&PathBuf| std::fs::metadata(p).is_ok_and(|m| m.len() < 10 << 20);
    let texts: Vec<Vec<u8>> = programs.iter().filter(small).filter_map(|p| std::fs::read(p).ok()).collect();
    // Once through each text for all names, as this is done in every build.
    let wanted: Vec<Vec<u8>> = all.iter().map(|(name, _)| format!("{name}\0").into_bytes()).collect();
    let mut is_named = vec![false; all.len()];
    // Most parts of a program are too short for any.
    let shortest = wanted.iter().map(Vec::len).min().unwrap_or(0);
    let parts = texts.iter().flat_map(|text| text.split_inclusive(|byte| *byte == 0));
    for part in parts.filter(|part| part.len() >= shortest) {
        for (wanted, is_named) in wanted.iter().zip(&mut is_named) {
            *is_named |= part.ends_with(wanted);
        }
    }
    let loaded: Vec<_> = all.iter().zip(is_named).filter(|(_, named)| *named).map(|(one, _)| one.clone()).collect();
    // If none is named, it is unclear which matter, so all do.
    let used = if loaded.is_empty() { all } else { loaded };
    let mut found: Vec<PathBuf> = used.into_iter().filter_map(|(_, path)| real(&path).ok()).collect();
    found.sort();
    found.dedup();
    found
}

/// Points `at` to the folder `target`, unless it does already.
pub fn make_link(at: &Path, target: &Path) -> Result<()> {
    let is_made = || std::fs::canonicalize(at).is_ok_and(|p| crate::files::plain(p) == target);
    let make = || -> std::io::Result<()> {
        std::fs::create_dir_all(at.parent().expect("a link has a folder"))?;
        // Made elsewhere and moved, so that nobody finds it half made.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let aside = at.with_extension(format!("new-{}-{number}", std::process::id()));
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&aside);
            std::os::unix::fs::symlink(target, &aside)?;
            std::fs::rename(aside, at)
        }
        #[cfg(windows)]
        {
            let _ = std::fs::remove_dir(&aside);
            junction::create(target, &aside)?;
            let mut done = std::fs::rename(&aside, at);
            // Windows replaces no folder. What is there may lead elsewhere, or be what an interrupted build left.
            if done.is_err() && !is_made() {
                let _ = std::fs::remove_dir(at);
                done = std::fs::rename(&aside, at);
            }
            if done.is_err() {
                // This takes the link away, not what it leads to.
                let _ = std::fs::remove_dir(&aside);
            }
            done
        }
    };
    let mut tries = 0;
    // Another build may be making it too, and get in our way.
    while !is_made() {
        match make() {
            Err(e) if tries == 50 => fail!("cannot link {} to {}: {e}", at.display(), target.display()),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Ok(()) => return Ok(()),
        }
        tries += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_can_be_made_by_several_at_once() {
        for _ in 0..50 {
            let dir = tempfile::tempdir().unwrap();
            let target = real(dir.path()).unwrap().join("target");
            std::fs::create_dir(&target).unwrap();
            let at = dir.path().join("links/root");
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| make_link(&at, &target).unwrap());
                }
            });
            assert_eq!(real(&at).unwrap(), target);
        }
    }

    #[test]
    fn a_link_that_leads_elsewhere_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let base = real(dir.path()).unwrap();
        let at = base.join("root");
        for name in ["one", "two"] {
            std::fs::create_dir(base.join(name)).unwrap();
            std::fs::write(base.join(name).join("file"), name).unwrap();
        }
        // An empty folder is what an interrupted build could leave on Windows.
        #[cfg(windows)]
        std::fs::create_dir(&at).unwrap();
        for name in ["one", "two", "one"] {
            make_link(&at, &base.join(name)).unwrap();
            assert_eq!(std::fs::read_to_string(at.join("file")).unwrap(), name);
        }
        assert!(base.join("two/file").exists());
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 3);
    }

    #[test]
    fn an_updated_xcode_is_another() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(xcode(Some(dir.path())), None);
        std::fs::create_dir(dir.path().join("SDKs")).unwrap();
        let first = xcode(Some(dir.path()));
        assert!(first.is_some() && first == xcode(Some(dir.path())));
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::create_dir(dir.path().join("SDKs/MacOSX99.sdk")).unwrap();
        assert_ne!(first, xcode(Some(dir.path())));
    }

    #[test]
    fn only_the_libraries_a_program_loads_count() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["libLLVM.so.22.1", "libLLVM.so.23.1", "libLLVM.so.23.10", "libclang-cpp.so.23.1", "libz.so"] {
            std::fs::write(at(name), name).unwrap();
        }
        std::fs::write(at("clang"), "\x7fELF\0libclang-cpp.so.23.1\0libLLVM.so.23.1\0libz.so\0").unwrap();
        std::fs::write(at("static"), "\x7fELF\0").unwrap();
        let names = |program: &str| -> Vec<String> {
            let found =
                libraries(&["libLLVM", "libclang-cpp"], &[dir.path().join("lib"), dir.path().into()], &[at(program)]);
            found.iter().map(|p| p.file_name().unwrap().to_str().unwrap().into()).collect()
        };
        assert_eq!(names("clang"), ["libLLVM.so.23.1", "libclang-cpp.so.23.1"]);
        assert_eq!(names("static").len(), 4, "in doubt, all count");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("libLLVM.so.22.1", at("libLLVM-22.so")).unwrap();
            assert_eq!(names("static").len(), 4, "a link is not another library");
        }
    }
}
