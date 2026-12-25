//! GCC, which scans by itself. `g++` is only a driver: it starts the programs that do the work.
use super::{Compile, Compiler, Compiling, Link, LinkArguments, Linker, Linking, Opening, Scanning, gcm};
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
use crate::manifest::Profile;
use crate::process::{Cmd, Long, run};
use crate::resolve::{Language, link as link_to};
use crate::scan::parse_depfile;
use crate::toolchain::{Toolchain, by_link, chosen_flags, linked_program, text};
use crate::{Error, Result, fail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The oldest GCC Robin supports.
const OLDEST: (u32, u32) = (16, 1);

/// How the name of a BMI ends.
pub const BMI: &str = "gcm";

/// The linker that GCC takes unless a flag names another.
pub const LINKER: &str = "ld";

/// How the driver is asked for the programs that do its work, and whether there is no toolchain without them. The
/// shared libraries that they load do not count.
const PARTS: [(&str, bool); 8] = [
    ("-print-prog-name=cc1plus", true),
    ("-print-prog-name=as", true),
    ("-print-prog-name=ar", true),
    ("-print-prog-name=collect2", true),
    // For C, and for `-flto`.
    ("-print-prog-name=cc1", false),
    ("-print-prog-name=lto1", false),
    ("-print-prog-name=lto-wrapper", false),
    ("-print-file-name=liblto_plugin.so", false),
];

/// The variable that names the file which says where modules are. As a flag, that would be written into every object
/// with `-g`, and the file has another name in every run.
const MAPPER: &str = "CXX_MODULE_MAPPER";

/// Keeps rules about modules out of the list of files. Only C++ knows the flag.
const PLAIN_LIST: &str = "-Mno-modules";

/// `system` is the one that Robin runs on.
pub fn check_can_build(profile: &Profile, system: &str) -> Result<()> {
    if system != "linux" {
        fail!("`compiler` is GCC, which Robin builds with on Linux only");
    }
    let settings = [("lto", profile.lto.is_some()), ("sanitize_ignore", profile.sanitize_ignore.is_some())];
    if let Some((setting, _)) = settings.iter().find(|(_, is_set)| *is_set) {
        fail!("Robin has no `{setting}` with GCC");
    }
    Ok(())
}

pub fn open(what: &Opening) -> Result<Toolchain> {
    let Opening { ws, name, root, files, cache } = *what;
    let compiler = &ws.toolchains[name].compiler;
    let bin = root.join("bin");
    let (driver, ar) = (bin.join(compiler.program()), bin.join(compiler.archiver()));
    for tool in [&driver, &ar] {
        if !tool.is_file() {
            fail!("there is no {}", tool.display());
        }
    }

    // The driver and the archiver look there for programs that they know only by name.
    let path = std::env::var_os("PATH").unwrap_or_default();
    // An empty one would be the folder that a program runs in.
    let others = std::env::split_paths(&path).filter(|folder| !folder.as_os_str().is_empty());
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(others))
        .map_err(|e| Error(format!("cannot put {} on PATH: {e}", bin.display())))?;
    let env = BTreeMap::from([
        ("PATH".to_string(), path.to_string_lossy().into_owned()),
        // GCC takes this for the name of the folder it runs in, so it writes the same one in every checkout.
        ("PWD".to_string(), "/proc/self/cwd".to_string()),
    ]);

    let linked = linked_program(name, root, compiler.program())?;
    let as_named: &[&str] = if linked.is_some() { &["-no-canonical-prefixes"] } else { &[] };
    let ask = |question: &[&str]| -> Result<String> {
        let args = as_named.iter().chain(question).map(|arg| arg.to_string()).collect();
        let cmd = Cmd { program: driver.clone(), args, cwd: ws.root.clone(), env: env.clone(), long: Long::Direct };
        let done = run(&cmd, &ws.root)?;
        if !done.ok {
            let said = String::from_utf8_lossy(&done.stderr);
            fail!("{} {} failed: {said}", driver.display(), question.join(" "));
        }
        Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
    };
    // Each answer costs a process, and they only change with the driver.
    let driver_id = files.hash(text(&driver)?)?.to_string();
    let key = Hash::of(&[b"gcc 1", driver_id.as_bytes(), text(&driver)?.as_bytes()]);
    // Only a name means the program of that name on PATH.
    let place = |answer: &String| if answer.contains('/') { PathBuf::from(answer) } else { bin.join(answer) };
    let known = cache.get::<(String, Vec<String>)>(Kind::Actions, key);
    // One that was missing may have been installed since.
    let known = known.filter(|(_, parts)| parts.iter().all(|part| place(part).is_file()));
    let (version, parts) = match known {
        Some(known) => known,
        None => {
            // The second is for those too old to know the first.
            let version = ask(&["-dumpfullversion", "-dumpversion"])?;
            check_version(&version).map_err(|e| Error(format!("{} is {e}", driver.display())))?;
            let parts = PARTS.iter().map(|(question, _)| ask(&[question])).collect::<Result<_>>()?;
            cache.put(Kind::Actions, key, &(&version, &parts))?;
            (version, parts)
        }
    };
    check_version(&version).map_err(|e| Error(format!("{} is {e}", driver.display())))?;

    let mut id = vec!["gcc".to_string(), driver_id, files.hash(text(&ar)?)?.to_string()];
    for ((question, is_needed), part) in PARTS.iter().zip(&parts) {
        let part = place(part);
        if part.is_file() {
            id.extend([question.to_string(), files.hash(text(&part)?)?.to_string()]);
        } else if *is_needed {
            fail!("there is no {}, which {} starts", part.display(), driver.display());
        }
    }
    let id = Hash::of(&id.iter().map(|part| part.as_bytes()).collect::<Vec<_>>());

    let mut base_flags: Vec<String> = as_named.iter().map(|flag| flag.to_string()).collect();
    base_flags.push("-ffile-prefix-map=/proc/self/cwd=.".into());
    // It would otherwise resolve the paths of the standard library's headers, if that makes them shorter.
    base_flags.push("-fno-canonical-system-headers".into());
    base_flags.extend(chosen_flags(ws, name, cache)?);
    let cxx = linked.unwrap_or(driver);
    Ok(Toolchain { name: name.into(), compiler: Compiler::Gcc, id, scanner: cxx.clone(), cxx, ar, base_flags, env })
}

fn check_version(version: &str) -> Result<()> {
    let mut numbers = version.split('.').map(|number| number.parse::<u32>().unwrap_or(0));
    if (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) < OLDEST {
        fail!("GCC {version}; Robin needs GCC {}.{} or newer", OLDEST.0, OLDEST.1);
    }
    Ok(())
}

/// Asks GCC for the manifest of its library, which can be another one for each processor.
pub fn std_manifest(toolchain: &Toolchain, platform_flags: &[String], root: &Path, cache: &Cache) -> Result<String> {
    const NAME: &str = "libstdc++.modules.json";
    let mut args = toolchain.base_flags.clone();
    args.extend(platform_flags.iter().cloned());
    args.push(format!("-print-file-name={NAME}"));
    let (id, cxx) = (toolchain.id.to_string(), toolchain.cxx.display().to_string());
    let mut parts = vec![b"std manifest".as_slice(), id.as_bytes(), cxx.as_bytes()];
    parts.extend(args.iter().map(|a| a.as_bytes()));
    let key = Hash::of(&parts);
    if let Some(known) = cache.get::<String>(Kind::Actions, key)
        && root.join(&known).is_file()
    {
        return Ok(known);
    }
    let said = ask(toolchain, args, root)?;
    // Only its name means that there is none.
    if !said.contains('/') || !root.join(&said).is_file() {
        fail!("toolchain `{}`: GCC finds no {NAME}; name one with std.manifest", toolchain.name);
    }
    let found = by_link(&toolchain.name, &root.join(said), root)?;
    cache.put(Kind::Actions, key, &found)?;
    Ok(found)
}

/// What the driver answers to the last of `args`.
fn ask(toolchain: &Toolchain, args: Vec<String>, root: &Path) -> Result<String> {
    let cmd = command(toolchain, args, root);
    Ok(String::from_utf8_lossy(&run(&cmd, root)?.stdout).trim().to_string())
}

fn command(toolchain: &Toolchain, args: Vec<String>, root: &Path) -> Cmd {
    let (program, env) = (toolchain.cxx.clone(), toolchain.env.clone());
    Cmd { program, args, cwd: root.into(), env, long: Long::File }
}

pub fn language_flags(language: Language) -> &'static [&'static str] {
    match language {
        // It does not know every name that a module's interface may have.
        Language::Cxx => &["-fmodules", "-x", "c++"],
        Language::C => &["-x", "c"],
        Language::Asm => &["-x", "assembler"],
        Language::PreprocessedAsm => &["-x", "assembler-with-cpp"],
    }
}

pub fn scan(toolchain: &Toolchain, args: &[String], source: &str, aside: &Path, root: &Path) -> Scanning {
    let (depfile, answer) = (aside.with_added_extension("d"), aside.with_added_extension("json"));
    let mut all = args.to_vec();
    all.extend(["-E", "-M", "-MT", "x", "-MF"].map(String::from));
    all.push(depfile.display().to_string());
    all.extend(["-fdeps-format=p1689r5", "-fdeps-target=x"].map(String::from));
    all.push(format!("-fdeps-file={}", answer.display()));
    if Language::of(source) == Some(Language::Cxx) {
        all.push(PLAIN_LIST.into());
    }
    all.extend([source, "-o", "/dev/null"].map(String::from));
    Scanning { cmd: command(toolchain, all, root), answer: Some(answer), depfile }
}

/// A scan cannot have a map, since GCC wants every import in it. Without one, it takes a header for a module if it finds
/// that in its own folder, and then does not list what the header reads.
pub fn check_requires(requires: &[String]) -> Result<()> {
    if let Some(header) = requires.iter().find(|name| name.contains('/')) {
        fail!("GCC takes the header {header} for a module, from the folder `gcm.cache`; remove that folder");
    }
    Ok(())
}

pub fn scan_hint(said: &str) -> Option<&'static str> {
    // It may name more languages in between.
    let is_cxx_flag = said.contains("is valid for C++") && said.contains("but not for C");
    is_cxx_flag.then_some("put flags for C++ alone in `cxx_flags`")
}

/// GCC reads a header of the standard library that a module has too, if it comes before the import. After it, it takes
/// what the header declares for something else of the same name. It then says where the module has it from.
pub fn compile_hint(said: &str, source: &str, batched: &[String]) -> Option<&'static str> {
    // Whether the last error is such a clash in a header, and whether what follows it is from a module.
    let (mut clashes, mut is_imported) = (false, false);
    for line in without_colours(said).lines() {
        if let Some((place, what)) = line.split_once(": error: ") {
            // One in a source itself is its own. A batch has its sources by `-I.`, so with a dot in front.
            let place = files::normal(place);
            let is_in = |file: &str| place.strip_prefix(file).is_some_and(|rest| rest.starts_with(':'));
            let in_header = !is_in(source) && !batched.iter().any(|file| is_in(file));
            clashes = in_header && ["redefinition of ", "conflicting declaration "].iter().any(|w| what.starts_with(w));
            is_imported = false;
        } else if line.starts_with("of module ") || line.starts_with("In module ") {
            is_imported = true;
        } else if clashes && is_imported && line.contains(": note: ") {
            return Some(match batched {
                [] => "with GCC, include standard headers before the first `import`",
                // A source that imports by its own text is in no batch.
                _ => {
                    "with GCC, include standard headers before the first `import`; if a header imports, set `unity = 0` \
                     for the target, as other sources of the batch come after it"
                }
            });
        }
    }
    None
}

/// `said` without what `-fdiagnostics-color=always` puts in it. Links are left, as they only come after a message.
fn without_colours(said: &str) -> String {
    let mut parts = said.split("\x1b[");
    let first = parts.next().unwrap_or_default().to_string();
    // Each code ends with a letter.
    parts.fold(first, |text, part| {
        text + part.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';').get(1..).unwrap_or_default()
    })
}

pub fn compile(toolchain: &Toolchain, what: &Compile, aside: &str, root: &Path) -> Result<Compiling> {
    let named = |ending: &str| format!("{aside}.{ending}");
    let (object, bmi) = (what.object.then(|| named("o")), what.provides.map(|_| named(BMI)));
    let depfile = (what.language != Language::Asm).then(|| named("d"));
    let mut args = what.args.to_vec();
    // Names that have to be unique, such as those that `-flto` makes up, are random otherwise.
    args.push(format!("-frandom-seed={}", what.source));
    match &object {
        None => args.extend(["-fmodule-only", "-c", what.source].map(String::from)),
        Some(object) => args.extend(["-c", what.source, "-o", object].map(String::from)),
    }
    if let Some(depfile) = &depfile {
        args.extend(["-MD", "-MT", "x", "-MF", depfile].map(String::from));
    }
    let mut own = Vec::new();
    let is_cxx = what.language == Language::Cxx;
    if is_cxx {
        args.push(PLAIN_LIST.into());
    }
    let mut cmd = command(toolchain, args, root);
    if is_cxx {
        // Also if there are none: without a map, GCC looks for modules and headers in its folder `gcm.cache`.
        let mut modules: String =
            what.modules.iter().map(|(name, bmi)| format!("{name} {}\n", Compiler::Gcc.bmi(*bmi))).collect();
        if let (Some(name), Some(bmi)) = (what.provides, &bmi) {
            modules += &format!("{name} {bmi}\n");
        }
        let map = named("map");
        std::fs::write(root.join(&map), modules).map_err(|e| Error(format!("cannot write {map}: {e}")))?;
        cmd.env.insert(MAPPER.into(), map.clone());
        own.push(map);
    }
    Ok(Compiling { cmd, object, bmi, depfile, own })
}

/// Takes out what differs in every run.
pub fn finish_bmi(file: &Path) -> Result<()> {
    let bytes = std::fs::read(file).map_err(|e| Error(format!("cannot read the new BMI: {e}")))?;
    std::fs::write(file, gcm::without_readme(&bytes)?).map_err(|e| Error(format!("cannot write the new BMI: {e}")))
}

pub fn archive(toolchain: &Toolchain, members: &[&str], output: &str, folder: &Path) -> Cmd {
    // `q` adds without looking for members to replace, and `D` leaves out times and owners.
    let args = ["qcsD", output].iter().chain(members).map(|arg| arg.to_string()).collect();
    let (program, env) = (toolchain.ar.clone(), toolchain.env.clone());
    Cmd { program, args, cwd: folder.into(), env, long: Long::File }
}

/// Finds the linker that GCC starts by itself. One that a `-fuse-ld=` names does not count yet.
pub fn linker(toolchain: &Toolchain, name: &str, root: &Path, files: &Files) -> Result<Linker> {
    let mut args = toolchain.base_flags.clone();
    args.push(format!("-print-prog-name={name}"));
    let said = ask(toolchain, args, root)?;
    // Only a name means the program of that name on PATH, where the toolchain's folder comes first.
    let path = if said.contains('/') { said } else { format!("{}/bin/{said}", link_to(&toolchain.name, "root")) };
    let program = root.join(&path);
    if !program.is_file() {
        fail!("toolchain `{}`: there is no {path} to link with", toolchain.name);
    }
    Ok(Linker { id: files.hash(text(&program)?)?, path })
}

pub fn link_arguments(toolchain: &Toolchain, what: &Link) -> LinkArguments {
    let mut flags = toolchain.base_flags.clone();
    flags.extend(what.platform_flags.iter().cloned());
    if what.is_plugin {
        flags.push("-shared".into());
    }
    flags.extend(what.link_flags.iter().cloned());
    let mut all = flags.clone();
    for input in what.inputs {
        match input.whole {
            true => all.extend(["-Wl,--whole-archive", &input.path, "-Wl,--no-whole-archive"].map(String::from)),
            false => all.push(input.path.clone()),
        }
    }
    all.extend(what.system_libs.iter().map(|lib| format!("-l{lib}")));
    LinkArguments { flags, all }
}

pub fn link(toolchain: &Toolchain, args: &[String], aside: &str, root: &Path) -> Linking {
    let (output, list) = (format!("{aside}.out"), format!("{aside}.d"));
    let mut args = args.to_vec();
    args.extend([format!("-Wl,--dependency-file={list}"), "-o".into(), output.clone()]);
    Linking { cmd: command(toolchain, args, root), output, list }
}

pub fn read_link_list(list: &[u8]) -> Vec<String> {
    parse_depfile(&String::from_utf8_lossy(list))
}

/// Without a map of modules: no editor reads GCC's BMIs, and those that build modules find them by their sources. They
/// do that with Clang, so the flags are such that it can.
pub fn database_entry(toolchain: &Toolchain, what: &Compile, output: &str) -> Vec<String> {
    let mut args = vec![toolchain.cxx.display().to_string()];
    // To Clang, this flag asks for modules made of headers, which fails for the C library's. It needs none for others.
    args.extend(what.args.iter().filter(|arg| *arg != "-fmodules").cloned());
    if what.provides.is_some_and(|module| module == "std" || module.starts_with("std.")) {
        // With `-Werror`, clangd would give up on the module. GCC does not mind a `-Wno-` that it does not know.
        args.extend(Compiler::Clang.std_flags().iter().map(|flag| flag.to_string()));
    }
    args.extend(["-c", what.source, "-o", output].map(String::from));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_their_numbers() {
        for good in ["16.1.0", "16.2.1", "17.0.1", "100.1.0"] {
            check_version(good).unwrap();
        }
        for old in ["16.0.1", "9.5.0", "4.9.4", "none"] {
            assert!(check_version(old).is_err(), "{old}");
        }
    }

    #[test]
    fn only_linux_will_do() {
        let profile = toml::from_str("").unwrap();
        check_can_build(&profile, "linux").unwrap();
        for other in ["macos", "windows"] {
            assert!(check_can_build(&profile, other).unwrap_err().to_string().contains("`compiler`"));
        }
    }

    #[test]
    fn a_header_that_a_module_has_too_gets_a_hint() {
        // From GCC 16.2.1, for a header after `import std` and for one after a module of one's own.
        let redefined = "\
In file included from /usr/include/c++/16/cstdint:40,
                 from use.cpp:2:
/usr/include/c++/16/bits/c++config.h:355:15: error: redefinition of 'void std::__terminate()'
  355 |   inline void __terminate() _GLIBCXX_USE_NOEXCEPT
      |               ^~~~~~~~~~~
In file included from /usr/include/c++/16/cctype:46,
                 from /usr/include/c++/16/bits/std.cc:26,
of module std, imported at use.cpp:1:
/usr/include/c++/16/bits/c++config.h:355:15: note: 'void std::__terminate()' previously defined here
";
        let conflicting = "\
In file included from use.cpp:2:
own.h:2:8: error: conflicting declaration 'struct Own'
    2 | struct Own { int a; };
      |        ^~~
In file included from held.cppm:2,
of module held, imported at use.cpp:1:
own.h:2:8: note: previous declaration as 'struct Own'
";
        for said in [redefined, conflicting] {
            assert!(compile_hint(said, "use.cpp", &[]).is_some(), "{said}");
        }
        // With `-fdiagnostics-color=always -fdiagnostics-urls=always`. Only what follows a message can be a link.
        let coloured = "\
In file included from \x1b[01m\x1b[Kuse.cpp:2\x1b[m\x1b[K:
\x1b[01m\x1b[K/usr/include/c++/16/bits/c++config.h:588:3:\x1b[m\x1b[K \x1b[01;31m\x1b[Kerror: \x1b[m\x1b[Kredefinition of \
'\x1b[01m\x1b[Kconstexpr bool std::\x1b[01;32m\x1b[K__is_constant_evaluated\x1b[m\x1b[K()\x1b[m\x1b[K'
In file included from \x1b[01m\x1b[Kheld.cppm:2\x1b[m\x1b[K,
of module \x1b[01m\x1b[Kheld\x1b[m\x1b[K, imported at \x1b[01m\x1b[Kuse.cpp:1\x1b[m\x1b[K:
\x1b[01m\x1b[K/usr/include/c++/16/bits/c++config.h:588:3:\x1b[m\x1b[K \x1b[01;36m\x1b[Knote: \x1b[m\x1b[K\
'\x1b[01m\x1b[Kconstexpr bool std::\x1b[01;32m\x1b[K__is_constant_evaluated\x1b[m\x1b[K()\x1b[m\x1b[K' previously defined here
\x1b[01m\x1b[K/usr/include/c++/16/type_traits:266:13:\x1b[m\x1b[K \x1b[01;31m\x1b[Kerror: \x1b[m\x1b[Kexpected \
template-name before '\x1b[01m\x1b[K<\x1b[m\x1b[K' token [\x1b[01;31m\x1b[K\x1b]8;;https://gcc.gnu.org/\x07\
-Wtemplate-body\x1b]8;;\x07\x1b[m\x1b[K]
";
        assert!(compile_hint(coloured, "use.cpp", &[]).is_some());
        assert_eq!(compile_hint(coloured, "/usr/include/c++/16/bits/c++config.h", &[]), None, "in the source itself");
        // Without a module, and with one that another error is about.
        let twice = "\
In file included from use.cpp:2:
own.h:2:8: error: redefinition of 'struct Own'
own.h:1:8: note: previous definition of 'struct Own'
In module held, imported at use.cpp:1:
held.cppm: In instantiation of 'T held@held(T) [with T = int]':
held.cppm:6:48: error: request for member 'nothing' in 't', which is of non-class type 'int'
held.cppm:6:40: note: something else
";
        assert_eq!(compile_hint(twice, "use.cpp", &[]), None);
    }

    #[test]
    fn a_flag_for_another_language_gets_a_hint() {
        for said in [
            "cc1: error: command-line option '-std=c++23' is valid for C++/ObjC++ but not for C [-Werror]",
            "cc1: error: command-line option '-fno-rtti' is valid for C++/D/ObjC++ but not for C [-Werror]",
        ] {
            assert!(scan_hint(said).is_some(), "{said}");
        }
        let other = "cc1plus: error: command-line option '-Wimplicit' is valid for C/ObjC but not for C++ [-Werror]";
        assert_eq!(scan_hint(other), None);
    }
}
