//! Clang, with the scanner and the archiver that come with it.
use super::{Compile, Compiler, Compiling, Link, LinkArguments, Linker, Linking, Opening, Scanning};
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash, plain};
use crate::process::{Cmd, Long, run};
use crate::resolve::{Language, link as toolchain_link};
use crate::scan::parse_depfile;
use crate::toolchain::{Toolchain, chosen_flags, real, text, xcrun};
use crate::{Error, Result, fail};
use std::path::{Path, PathBuf};

/// The oldest clang Robin supports.
const OLDEST: (u32, u32) = (23, 1);

/// How the name of a BMI ends.
pub const BMI: &str = "pcm";

/// A Mac's own linker is the one that knows its systems best.
pub const LINKER: &str = if cfg!(target_os = "macos") { "ld" } else { "ld.lld" };

/// What makes clang take any file for a module's interface.
const MODULE: [&str; 2] = ["-x", "c++-module"];

pub fn open(what: &Opening) -> Result<Toolchain> {
    let Opening { ws, name, root, files, cache } = *what;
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
    let key = Hash::of(&[b"toolchain", id.to_string().as_bytes(), text(root)?.as_bytes()]);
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

    let resources = std::fs::canonicalize(&resources).map(plain).unwrap_or(resources.into());
    let resources = match resources.strip_prefix(root) {
        Ok(inside) => format!("{}/{}", toolchain_link(name, "root"), text(inside)?.replace('\\', "/")),
        Err(_) => text(&resources)?.to_string(),
    };
    let mut base_flags: Vec<String> =
        ["--no-default-config", "-resource-dir", &resources, "-Xclang", "-fmodule-file-home-is-cwd"]
            .map(String::from)
            .into();
    base_flags.push("-fdebug-compilation-dir=.".into());
    // Objects for Windows hold the time otherwise. It means nothing for others.
    base_flags.push("-mno-incremental-linker-compatible".into());
    base_flags.extend(chosen_flags(ws, name, cache)?);
    // Clang looks for some libraries beside itself. Started by way of the link, and told not to resolve it, it names
    // them by that too, which is the same in every checkout. Where bin/clang++ is a link to some other folder, clang
    // has to resolve it to find anything. Windows cannot tell a program another path than its own.
    let clang = if cfg!(unix) && real(&clang)?.parent() == Some(real(&root.join("bin"))?.as_path()) {
        base_flags.push("-no-canonical-prefixes".into());
        PathBuf::from(format!("{}/bin/clang++", toolchain_link(name, "root")))
    } else {
        clang
    };
    Ok(Toolchain { name: name.into(), compiler: Compiler::Clang, id, cxx: clang, scan_deps, ar, base_flags })
}

/// The folders clang searches for headers when compiling with `flags`, those that do not exist included.
pub fn search_folders(toolchain: &Toolchain, flags: &[String], root: &Path) -> Result<Vec<String>> {
    let mut args = flags.to_vec();
    let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
    args.extend(["-v", "-fsyntax-only", "-x", "c++", nothing].map(String::from));
    let program = toolchain.cxx.clone();
    let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
    let done = run(&cmd, root)?;
    let said = String::from_utf8_lossy(&done.stderr);
    if !done.ok {
        fail!("{} -v failed: {said}", toolchain.cxx.display());
    }
    let missing = said.lines().filter_map(|l| l.strip_prefix("ignoring nonexistent directory \"")?.strip_suffix('"'));
    let listed =
        said.lines().skip_while(|l| !l.starts_with("#include \"...\"")).take_while(|l| *l != "End of search list.");
    let found = missing.chain(listed.filter_map(|l| l.strip_prefix(' ')));
    Ok(found.map(|f| files::normal(&f.replace('\\', "/"))).collect())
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

/// Asks clang for the manifest of the library the platform's flags choose.
pub fn std_manifest(toolchain: &Toolchain, platform_flags: &[String], root: &Path, cache: &Cache) -> Result<String> {
    let llvm = platform_flags.iter().any(|f| f == "-stdlib=libc++") || cfg!(target_os = "macos");
    let name = if llvm { "libc++.modules.json" } else { "libstdc++.modules.json" };
    let mut args = toolchain.base_flags.clone();
    args.extend(platform_flags.iter().cloned());
    args.push(format!("-print-file-name={name}"));
    let id = toolchain.id.to_string();
    let clang = toolchain.cxx.display().to_string();
    let mut parts = vec![b"std manifest".as_slice(), id.as_bytes(), clang.as_bytes()];
    parts.extend(args.iter().map(|a| a.as_bytes()));
    let key = Hash::of(&parts);
    if let Some(known) = cache.get::<String>(Kind::Actions, key)
        && root.join(&known).is_file()
    {
        return Ok(known);
    }
    let question = args.len() - 1;
    let mut ask = |text: String| -> Result<String> {
        args[question] = text;
        let (program, args) = (toolchain.cxx.clone(), args.clone());
        let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
        Ok(String::from_utf8_lossy(&run(&cmd, root)?.stdout).trim().to_string())
    };
    // Which of these knows depends on the system and the library. Homebrew's clang does not look in its own folder.
    let places = [
        ask("-print-library-module-manifest-path".into())?,
        ask(format!("-print-file-name={name}"))?,
        format!("{}/lib/c++/{name}", toolchain_link(&toolchain.name, "root")),
    ];
    let is_it = |place: &&String| files::name(&place.replace('\\', "/")) == name && root.join(place).is_file();
    let Some(real) = places.iter().find(is_it).and_then(|p| std::fs::canonicalize(root.join(p)).ok()).map(plain) else {
        fail!("toolchain `{}`: clang finds no {name}; name one with std.manifest", toolchain.name);
    };
    // Through the workspace's own link where possible, so that every checkout sees the same path.
    let home = toolchain_link(&toolchain.name, "root");
    let inside = std::fs::canonicalize(root.join(&home))
        .ok()
        .and_then(|h| Some(real.strip_prefix(plain(h)).ok()?.to_path_buf()));
    let found = match inside {
        Some(rest) => format!("{home}/{}", rest.display()),
        None => real.display().to_string(),
    };
    let found = found.replace('\\', "/");
    cache.put(Kind::Actions, key, &found)?;
    Ok(found)
}

pub fn language_flags(language: Language) -> &'static [&'static str] {
    // `clang++` would take C for C++. The assembler has no use for many flags, and that is no reason to warn.
    match language {
        Language::Cxx => &[],
        Language::C => &["-x", "c"],
        Language::Asm => &["-Wno-unused-command-line-argument", "-x", "assembler"],
        Language::PreprocessedAsm => &["-Wno-unused-command-line-argument", "-x", "assembler-with-cpp"],
    }
}

pub fn scan(toolchain: &Toolchain, args: &[String], source: &str, aside: &Path, root: &Path) -> Scanning {
    let depfile = aside.with_added_extension("d");
    let mut all: Vec<String> = ["-format=p1689", "--"].map(String::from).into();
    all.push(toolchain.cxx.display().to_string());
    all.extend(args.iter().cloned());
    all.extend(["-c", source, "-o", "x", "-MD", "-MT", "x", "-MF"].map(String::from));
    all.push(depfile.display().to_string());
    let program = toolchain.scan_deps.clone();
    let cmd = Cmd { program, args: all, cwd: root.into(), env: Default::default(), long: Long::File };
    Scanning { cmd, answer: None, depfile }
}

pub fn scan_hint(said: &str) -> Option<&'static str> {
    said.contains("not allowed with 'C'").then_some("put flags for C++ alone in `cxx_flags`")
}

pub fn compile(toolchain: &Toolchain, what: &Compile, aside: &str, root: &Path) -> Compiling {
    let named = |ending: &str| format!("{aside}.{ending}");
    let (object, bmi) = (what.object.then(|| named("o")), what.provides.map(|_| named(BMI)));
    let depfile = (what.language != Language::Asm).then(|| named("d"));
    let mut args = with_modules(what);
    match &object {
        None => args.extend(["--precompile-reduced-bmi", what.source, "-o", &named(BMI)].map(String::from)),
        Some(object) => {
            args.extend(["-c", what.source, "-o", object].map(String::from));
            if let Some(bmi) = &bmi {
                args.extend(["-fmodules-reduced-bmi".to_string(), format!("-fmodule-output={bmi}")]);
            }
        }
    }
    if let Some(depfile) = &depfile {
        args.extend(["-MD", "-MT", "x", "-MF", depfile].map(String::from));
    }
    let program = toolchain.cxx.clone();
    let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
    Compiling { cmd, object, bmi, depfile, own: vec![] }
}

pub fn archive(toolchain: &Toolchain, members: &[&str], output: &str, folder: &Path) -> Cmd {
    // `q` adds without looking for members to replace, and `D` leaves out times and owners.
    let args = ["qcsD", output].iter().chain(members).map(|arg| arg.to_string()).collect();
    // On Windows, it would otherwise read the file by the rules there.
    let long = Long::FileAfter("--rsp-quoting=posix");
    Cmd { program: toolchain.ar.clone(), args, cwd: folder.into(), env: Default::default(), long }
}

pub fn linker(toolchain: &Toolchain, name: &str, root: &Path, files: &Files, cache: &Cache) -> Result<Linker> {
    let home = toolchain_link(&toolchain.name, "root");
    let path = if cfg!(target_os = "macos") {
        xcrun(&["--find", name], root, cache)?
    } else {
        format!("{home}/bin/{name}{}", std::env::consts::EXE_SUFFIX)
    };
    let program = root.join(&path);
    if !program.is_file() {
        fail!("toolchain `{}`: there is no {path} to link with", toolchain.name);
    }
    let mut parts = vec![program];
    let home = root.join(home);
    parts.extend(libraries(&[home.join("lib"), home.join("lib64")], &parts));
    let mut id = Vec::new();
    for part in &parts {
        id.push(files.hash(text(part)?)?.to_string());
    }
    Ok(Linker { path, id: Hash::of(&id.iter().map(|h| h.as_bytes()).collect::<Vec<_>>()) })
}

pub fn link_arguments(toolchain: &Toolchain, what: &Link, linker: &Linker) -> LinkArguments {
    let mut flags = toolchain.base_flags.clone();
    flags.extend(what.platform_flags.iter().cloned());
    // Those are for compiling, and a link has no use for many of them.
    flags.extend(["-Wno-unused-command-line-argument".to_string(), format!("--ld-path={}", linker.path)]);
    if what.is_plugin {
        flags.push(if cfg!(target_os = "macos") { "-bundle" } else { "-shared" }.into());
    }
    flags.extend(what.link_flags.iter().cloned());
    let mut all = flags.clone();
    for input in what.inputs {
        if input.whole { all.extend(whole(&input.path)) } else { all.push(input.path.clone()) }
    }
    all.extend(what.system_libs.iter().map(|lib| format!("-l{lib}")));
    LinkArguments { flags, all }
}

pub fn link(toolchain: &Toolchain, args: &[String], aside: &str, root: &Path) -> Linking {
    let (output, list) = (format!("{aside}.out"), format!("{aside}.d"));
    let mut args = args.to_vec();
    if cfg!(target_os = "macos") {
        // The debug information names the objects, which should not depend on the checkout.
        args.extend([format!("-Wl,-dependency_info,{list}"), "-Wl,-oso_prefix,.".into()]);
    } else {
        args.push(format!("-Wl,--dependency-file={list}"));
    }
    args.extend(["-o".to_string(), output.clone()]);
    let program = toolchain.cxx.clone();
    let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
    Linking { cmd, output, list }
}

pub fn read_link_list(list: &[u8]) -> Vec<String> {
    if cfg!(target_os = "macos") { parse_dependency_info(list) } else { parse_depfile(&String::from_utf8_lossy(list)) }
}

/// The arguments that link every object of the archive at `path`.
fn whole(path: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        return vec![format!("-Wl,-force_load,{path}")];
    }
    vec!["-Wl,--whole-archive".into(), path.into(), "-Wl,--no-whole-archive".into()]
}

/// The files Apple's linker says it read. Each record is a byte that tells its kind, a path and a zero.
fn parse_dependency_info(bytes: &[u8]) -> Vec<String> {
    const READ: u8 = 0x10;
    let records = bytes.split(|b| *b == 0).filter_map(|record| record.split_first());
    records.filter(|(kind, _)| **kind == READ).map(|(_, path)| String::from_utf8_lossy(path).into_owned()).collect()
}

pub fn database_entry(toolchain: &Toolchain, what: &Compile, output: &str) -> Vec<String> {
    let mut args = vec![toolchain.cxx.display().to_string()];
    args.extend(with_modules(what));
    args.extend(["-c", what.source, "-o", output].map(String::from));
    args
}

/// The arguments that count, and those that say where modules are and whether this is one.
fn with_modules(what: &Compile) -> Vec<String> {
    let mut args = what.args.to_vec();
    args.extend(what.modules.iter().map(|(name, bmi)| format!("-fmodule-file={name}={}", Compiler::Clang.bmi(*bmi))));
    if what.provides.is_some() {
        args.extend(MODULE.map(String::from));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dependency_info() {
        let text = b"\x00ld-1200\0\x10/usr/lib/a.dylib\0\x11/none/b.dylib\0\x10m.o\0\x40out\0";
        assert_eq!(parse_dependency_info(text), ["/usr/lib/a.dylib", "m.o"]);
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
}
