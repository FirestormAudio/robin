//! Finds a toolchain and gives it a path that is the same in every checkout.
use crate::cache::{Cache, Kind};
use crate::files::{Files, Hash};
use crate::manifest::{CompilerName, Folder, Workspace};
use crate::process::{Cmd, Long, run};
use crate::resolve::{expand, link};
use crate::{Error, Result, fail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Toolchain {
    /// What the compiler is, wherever it is installed.
    pub id: Hash,
    /// By way of the workspace's own link if possible.
    pub clang: PathBuf,
    pub scan_deps: PathBuf,
    pub ar: PathBuf,
    /// Given to every compile.
    pub base_flags: Vec<String>,
}

/// The oldest clang Robin supports.
const OLDEST: (u32, u32) = (23, 1);

pub fn open(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let in_toolchain = |e: Error| Error(format!("toolchain `{name}`: {e}"));
    open_named(ws, name, files, cache).map_err(in_toolchain)
}

fn open_named(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let spec = &ws.toolchains[name];
    if let CompilerName::Gcc { program } = &spec.compiler {
        fail!("its compiler `{program}` is GCC, which Robin cannot build with yet");
    }
    let find = |folder: &Folder| real(&folder.find(&ws.root, |name| std::env::var_os(name).map(PathBuf::from))?);
    let root = find(&spec.root)?;
    make_link(&ws.root.join(link(name, "root")), &root)?;
    for (other, folder) in &spec.links {
        make_link(&ws.root.join(link(name, other)), &find(folder)?)?;
    }

    let program = |tool: &str| root.join("bin").join(format!("{tool}{}", std::env::consts::EXE_SUFFIX));
    let (clang, scan_deps, ar) = (program("clang++"), program("clang-scan-deps"), program("llvm-ar"));
    for tool in [&clang, &scan_deps, &ar] {
        if !tool.is_file() {
            fail!("there is no {}", tool.display());
        }
    }

    let mut parts = vec![clang.clone(), scan_deps.clone(), ar.clone()];
    parts.extend(libraries(&[root.join("lib"), root.join("lib64")], &parts));
    let mut id = Vec::new();
    for part in &parts {
        id.push(files.hash(text(part)?)?.to_string());
    }
    let id = Hash::of(&id.iter().map(|h| h.as_bytes()).collect::<Vec<_>>());

    // The two questions cost a process each, and the answers only change with the compiler.
    let key = Hash::of(&[b"toolchain", id.to_string().as_bytes(), text(&root)?.as_bytes()]);
    let (version, resources) = match cache.get::<(String, String)>(Kind::Actions, key) {
        Some(known) => known,
        None => {
            let ask = |question: &str| -> Result<String> {
                let args = vec!["--no-default-config".into(), question.into()];
                let cmd = Cmd {
                    program: clang.clone(),
                    args,
                    cwd: ws.root.clone(),
                    env: Default::default(),
                    long: Long::Direct,
                };
                let done = run(&cmd, &ws.root)?;
                if !done.ok {
                    fail!("{} {question} failed: {}", clang.display(), String::from_utf8_lossy(&done.stderr));
                }
                Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
            };
            let known = (ask("--version")?, ask("-print-resource-dir")?);
            check_version(&known.0).map_err(|e| Error(format!("{} is {e}", clang.display())))?;
            cache.put(Kind::Actions, key, &known)?;
            known
        }
    };
    check_version(&version).map_err(|e| Error(format!("{} is {e}", clang.display())))?;

    let resources = std::fs::canonicalize(&resources).map(crate::files::plain).unwrap_or(resources.into());
    let resources = match resources.strip_prefix(&root) {
        Ok(inside) => format!("{}/{}", link(name, "root"), text(inside)?.replace('\\', "/")),
        Err(_) => text(&resources)?.to_string(),
    };
    let mut base_flags: Vec<String> =
        ["--no-default-config", "-resource-dir", &resources, "-Xclang", "-fmodule-file-home-is-cwd"]
            .map(String::from)
            .into();
    base_flags.push("-fdebug-compilation-dir=.".into());
    // Objects for Windows hold the time otherwise. It means nothing for others.
    base_flags.push("-mno-incremental-linker-compatible".into());
    let folder = |text: &str| expand(text, |n| (n == "root" || spec.links.contains_key(n)).then(|| link(name, n)));
    match spec.sysroot.as_deref() {
        None => {}
        // Only a Mac has one, so a manifest can ask for it whatever the system.
        Some("xcrun") if !cfg!(target_os = "macos") => {}
        Some("xcrun") => base_flags
            .extend(["-isysroot".to_string(), xcrun(&["--sdk", "macosx", "--show-sdk-path"], &ws.root, cache)?]),
        Some(path) => base_flags.push(format!("--sysroot={}", folder(path)?)),
    }
    for flag in &spec.flags {
        base_flags.push(folder(flag)?);
    }
    // Clang looks for some libraries beside itself. Started by way of the link, and told not to resolve it, it names
    // them by that too, which is the same in every checkout. Where bin/clang++ is a link to some other folder, clang
    // has to resolve it to find anything. Windows cannot tell a program another path than its own.
    let clang = if cfg!(unix) && real(&clang)?.parent() == Some(real(&root.join("bin"))?.as_path()) {
        base_flags.push("-no-canonical-prefixes".into());
        PathBuf::from(format!("{}/bin/clang++", link(name, "root")))
    } else {
        clang
    };
    Ok(Toolchain { id, clang, scan_deps, ar, base_flags })
}

/// The folders clang searches for headers when compiling with `flags`, those that do not exist included.
pub fn search_folders(toolchain: &Toolchain, flags: &[String], root: &Path) -> Result<Vec<String>> {
    let mut args = flags.to_vec();
    let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
    args.extend(["-v", "-fsyntax-only", "-x", "c++", nothing].map(String::from));
    let program = toolchain.clang.clone();
    let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
    let done = run(&cmd, root)?;
    let said = String::from_utf8_lossy(&done.stderr);
    if !done.ok {
        fail!("{} -v failed: {said}", toolchain.clang.display());
    }
    let missing = said.lines().filter_map(|l| l.strip_prefix("ignoring nonexistent directory \"")?.strip_suffix('"'));
    let listed =
        said.lines().skip_while(|l| !l.starts_with("#include \"...\"")).take_while(|l| *l != "End of search list.");
    let found = missing.chain(listed.filter_map(|l| l.strip_prefix(' ')));
    Ok(found.map(|f| crate::files::normal(&f.replace('\\', "/"))).collect())
}

/// The LLVM libraries in `folders` that `programs` load. A distribution's clang is a small program around shared
/// libraries, so those are part of what it is; but it can have several versions installed side by side.
fn libraries(folders: &[PathBuf], programs: &[PathBuf]) -> Vec<PathBuf> {
    let is_library = |n: &str| {
        ["libLLVM", "libclang-cpp", "liblld"].iter().any(|l| n.starts_with(l))
            && (n.contains(".so") || n.ends_with(".dylib"))
    };
    let mut all: Vec<(String, PathBuf)> = Vec::new();
    for entry in folders.iter().flat_map(std::fs::read_dir).flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_library(&name) && entry.path().is_file() {
            all.push((name, entry.path()));
        }
    }
    // A program names each library it loads. A large one has most of LLVM inside, and is not worth searching.
    let small = |p: &&PathBuf| std::fs::metadata(p).is_ok_and(|m| m.len() < 10 << 20);
    let texts: Vec<Vec<u8>> = programs.iter().filter(small).filter_map(|p| std::fs::read(p).ok()).collect();
    let named = |name: &str| {
        let wanted = format!("{name}\0").into_bytes();
        texts.iter().any(|t| t.windows(wanted.len()).any(|w| w == wanted))
    };
    let loaded: Vec<_> = all.iter().filter(|(name, _)| named(name)).cloned().collect();
    // If none is named, it is unclear which matter, so all do.
    let used = if loaded.is_empty() { all } else { loaded };
    let mut found: Vec<PathBuf> = used.into_iter().filter_map(|(_, path)| real(&path).ok()).collect();
    found.sort();
    found.dedup();
    found
}

/// The linker for a toolchain's programs, and what stands for its contents. A Mac's own is the one that knows its
/// systems best.
pub fn linker(name: &str, root: &Path, files: &Files, cache: &Cache) -> Result<(String, Hash)> {
    let path = if cfg!(target_os = "macos") {
        xcrun(&["--find", "ld"], root, cache)?
    } else {
        format!("{}/bin/ld.lld{}", link(name, "root"), std::env::consts::EXE_SUFFIX)
    };
    let program = root.join(&path);
    if !program.is_file() {
        fail!("toolchain `{name}`: there is no {path} to link with");
    }
    let mut parts = vec![program];
    let home = root.join(link(name, "root"));
    parts.extend(libraries(&[home.join("lib"), home.join("lib64")], &parts));
    let mut id = Vec::new();
    for part in &parts {
        id.push(files.hash(text(part)?)?.to_string());
    }
    Ok((path, Hash::of(&id.iter().map(|h| h.as_bytes()).collect::<Vec<_>>())))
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
fn xcrun(question: &[&str], cwd: &Path, cache: &Cache) -> Result<String> {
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

fn check_version(text: &str) -> Result<()> {
    let line = text.lines().next().unwrap_or("");
    let wanted = format!("Robin needs clang {}.{} or newer", OLDEST.0, OLDEST.1);
    let numbers = line.split("clang version ").nth(1).map(|rest| {
        let mut parts = rest.split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().unwrap_or(0));
        (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
    });
    match numbers {
        Some(version) if version >= OLDEST && !line.starts_with("Apple") => Ok(()),
        _ => fail!("`{line}`; {wanted}"),
    }
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error(format!("{} is not valid Unicode", path.display())))
}

fn real(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(crate::files::plain(path)),
        Err(e) => fail!("cannot open {}: {e}", path.display()),
    }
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
    fn only_the_libraries_a_program_loads_count() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["libLLVM.so.22.1", "libLLVM.so.23.1", "libLLVM.so.23.10", "libclang-cpp.so.23.1", "libz.so"] {
            std::fs::write(at(name), name).unwrap();
        }
        std::fs::write(at("clang"), "\x7fELF\0libclang-cpp.so.23.1\0libLLVM.so.23.1\0libz.so\0").unwrap();
        std::fs::write(at("static"), "\x7fELF\0").unwrap();
        let names = |program: &str| -> Vec<String> {
            let found = libraries(&[dir.path().join("lib"), dir.path().into()], &[at(program)]);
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
}
