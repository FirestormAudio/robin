//! GCC, which scans by itself. `g++` is only a driver: it starts the programs that do the work.
use super::{Compile, Compiler, Compiling, Link, LinkArguments, Linker, Linking, Opening, Scanning, gcm};
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
use crate::flags::refuse_indirect;
use crate::process::{Cmd, Done, Long, run};
use crate::resolve::{Language, link as link_to};
use crate::scan::parse_depfile;
use crate::toolchain::{Toolchain, by_link, chosen_flags, libraries, linked_program, real, text};
use crate::{Error, Result, fail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The oldest GCC Robin supports.
const OLDEST: (u32, u32) = (16, 1);

/// How the name of a BMI ends.
pub const BMI: &str = "gcm";

/// How the names of the shared libraries start that have most of a linker in them, GNU's or LLVM's.
const LINKER_LIBRARIES: [&str; 5] = ["libbfd", "libctf", "libsframe", "liblld", "libLLVM"];

/// The linkers that load none of those.
const WHOLE_LINKERS: [&str; 3] = ["ld.gold", "ld.mold", "wild"];

/// What `collect2`, which starts the linker, takes before any other, also before one that a flag names.
const FIRST_LINKERS: [&str; 2] = ["real-ld", "collect-ld"];

/// Those that a cross-compiler takes from PATH too. Of others, it only takes one with its target in the name there.
const LINKERS_FOR_ALL: [&str; 3] = ["ld.lld", "ld.mold", "wild"];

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
    let done = answer(&command(toolchain, args, root), root)
        .map_err(|e| Error(format!("toolchain `{}`: {e}", toolchain.name)))?;
    Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
}

/// Runs `cmd`, whose last argument is a question for the driver.
fn answer(cmd: &Cmd, root: &Path) -> Result<Done> {
    let done = run(cmd, root)?;
    if !done.ok {
        let (driver, question) = (cmd.program.display(), cmd.args.last().map_or("", String::as_str));
        fail!("{driver} {question} failed:\n{}", String::from_utf8_lossy(&done.stderr).trim_end());
    }
    Ok(done)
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

/// What GCC says of a link with `flags`: what it reads, where it looks and the command that it would run.
fn about_link(toolchain: &Toolchain, flags: &[String], root: &Path) -> Result<String> {
    // With the first it runs nothing. The object does not have to be there.
    let args = ["-###"].into_iter().chain(flags.iter().map(String::as_str)).chain(["x.o"]).map(String::from).collect();
    // If it got them in a file, it would pass some of them on in another, and not show them.
    let done = run(&Cmd { long: Long::Direct, ..command(toolchain, args, root) }, root)?;
    let said = String::from_utf8_lossy(&done.stderr);
    if said.contains("because linking not done") {
        fail!("GCC does not link");
    }
    if !done.ok {
        // The rest is about GCC itself.
        let errors: Vec<&str> = said.lines().filter(|line| line.contains("error: ")).collect();
        fail!("{}", if errors.is_empty() { said.trim_end().to_string() } else { errors.join("\n") });
    }
    Ok(said.into_owned())
}

/// Finds the linker that GCC starts for a link. GCC is asked in every build that links: the answer can change though the
/// driver does not, as when a linker comes to be in a folder that it searches first.
pub fn linker_name(toolchain: &Toolchain, what: &Link, root: &Path) -> Result<String> {
    let flags = link_flags(toolchain, what);
    let find = || find_linker(toolchain, &about_link(toolchain, &flags, root)?, root);
    find().map_err(|e| Error(format!("toolchain `{}`: a link with the flags {}: {e}", toolchain.name, flags.join(" "))))
}

/// Which linker GCC starts, by what it `said` of the link.
fn find_linker(toolchain: &Toolchain, said: &str, root: &Path) -> Result<String> {
    // It is not the driver that finds the linker, but `collect2`.
    let args = shown_command(said).unwrap_or_default();
    match args.first() {
        None => fail!("GCC does not link"),
        Some(first) if files::name(first) != "collect2" => {
            fail!("GCC starts `{first}` to link, and Robin cannot tell which linker that takes")
        }
        Some(_) => {}
    }
    for arg in args.iter().filter(|arg| arg.starts_with('@')) {
        refuse_indirect(arg)?;
    }
    // GCC puts the flags in an order of its own, and the last counts.
    let name = match args.iter().rev().find_map(|arg| arg.strip_prefix("-fuse-ld=")) {
        None => "ld".to_string(),
        Some("wild") => "wild".to_string(),
        Some(name) => format!("ld.{name}"),
    };
    let told = |start: &str| said.lines().find_map(|line| line.strip_prefix(start));
    let is_file = |path: &String| root.join(path).is_file();

    // One that GCC was built for comes before all others.
    let built_for = told("Configured with: ").and_then(|all| all.split(' ').find_map(|o| o.strip_prefix("--with-ld=")));
    if let Some(built_for) = built_for {
        let ending = name.strip_prefix("ld").unwrap_or_default();
        if let Some(found) = [format!("{built_for}{ending}"), built_for.to_string()].into_iter().find(is_file) {
            return Ok(found);
        }
    }
    let folders = told("COMPILER_PATH=").unwrap_or_default().split(':').filter(|folder| !folder.is_empty());
    let names = FIRST_LINKERS.into_iter().chain([name.as_str()]);
    let mut places = names.flat_map(|name| folders.clone().map(move |folder| format!("{folder}{name}")));
    if let Some(found) = places.find(is_file) {
        return Ok(found);
    }
    // Then come the folders of PATH, where the toolchain's is first.
    let in_bin = |name: &str| format!("{}/bin/{name}", link_to(&toolchain.name, "root"));
    if !LINKERS_FOR_ALL.contains(&name.as_str())
        && let Some(target) = told("Target: ")
    {
        let own = format!("{target}-{name}");
        let is_there =
            std::env::split_paths(&toolchain.env["PATH"]).any(|folder| root.join(folder).join(&own).is_file());
        // A compiler for the machine itself takes the other one, though this may be there too.
        if is_there && ask(toolchain, vec!["-dumpspecs".into()], root)?.contains("*cross_compile:\n1") {
            return Ok(in_bin(&own));
        }
    }
    Ok(in_bin(&name))
}

/// The arguments of the last command that GCC shows with `-###`. Such a command follows a space at the start of a line,
/// and has an argument in quotes if it is not plain.
fn shown_command(said: &str) -> Option<Vec<String>> {
    let starts = said.match_indices("\n ").map(|(at, _)| &said[at + 1..]);
    starts.map(shown_arguments).filter(|args| !args.is_empty()).last()
}

/// The arguments up to the end of the line. In quotes, an argument can have more lines.
fn shown_arguments(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let (mut arg, mut is_quoted) = (None::<String>, false);
    let mut chars = line.chars();
    while let Some(char) = chars.next() {
        match char {
            '"' => {
                is_quoted = !is_quoted;
                arg.get_or_insert_default();
            }
            '\\' if is_quoted => arg.get_or_insert_default().extend(chars.next()),
            '\n' if !is_quoted => break,
            ' ' if !is_quoted => args.extend(arg.take()),
            _ => arg.get_or_insert_default().push(char),
        }
    }
    args.extend(arg);
    args
}

/// Reads the linker at `path`, which `linker_name` gave.
pub fn linker(toolchain: &Toolchain, path: &str, root: &Path, files: &Files) -> Result<Linker> {
    let program = root.join(path);
    if !program.is_file() {
        fail!("toolchain `{}`: there is no {path} to link with", toolchain.name);
    }
    let mut parts = vec![program];
    // Libraries that are not beside it do not count, such as Debian's libbfd.
    if let Some(home) = real(&parts[0])?.parent().and_then(Path::parent)
        && !WHOLE_LINKERS.iter().any(|name| path.ends_with(name))
    {
        let load =
            |programs: &[PathBuf]| libraries(&LINKER_LIBRARIES, &[home.join("lib"), home.join("lib64")], programs);
        // Those can load more of them, as libbfd does libsframe.
        let loaded = load(&parts);
        parts.extend(loaded);
        let loaded = load(&parts);
        parts.truncate(1);
        parts.extend(loaded);
    }
    let mut id = Vec::new();
    for part in &parts {
        id.push(files.hash(text(part)?)?.to_string());
    }
    Ok(Linker { path: path.into(), id: Hash::of(&id.iter().map(|part| part.as_bytes()).collect::<Vec<_>>()) })
}

/// The flags of a link, which come before its inputs.
fn link_flags(toolchain: &Toolchain, what: &Link) -> Vec<String> {
    let mut flags = toolchain.base_flags.clone();
    flags.extend(what.platform_flags.iter().cloned());
    if what.is_plugin {
        flags.push("-shared".into());
    }
    flags.extend(what.link_flags.iter().cloned());
    flags
}

pub fn link_arguments(toolchain: &Toolchain, what: &Link) -> LinkArguments {
    let flags = link_flags(toolchain, what);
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

/// Without a map of modules: no editor reads GCC's BMIs, and those that build modules find them by their sources.
pub fn database_entry(toolchain: &Toolchain, what: &Compile, output: &str) -> Vec<String> {
    let mut args = vec![toolchain.cxx.display().to_string()];
    args.extend(what.args.iter().cloned());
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

    #[test]
    fn reads_the_command_that_gcc_would_run() {
        let said = "Target: x\nCOLLECT_GCC_OPTIONS='-D' 'A= \"'\n /a/as -o \"b c\"\n \
                    \"/a+b/collect2\" \"\" -m elf \"a \\\"b\\\\ \\$c\nd\" \"-fuse-ld=lld\" x.o\nCOLLECT_GCC_OPTIONS='-g'\n";
        let args = ["/a+b/collect2", "", "-m", "elf", "a \"b\\ $c\nd", "-fuse-ld=lld", "x.o"];
        assert_eq!(shown_command(said).unwrap(), args);
        assert_eq!(shown_command("Target: x\nCOLLECT_GCC_OPTIONS='-g'\n"), None);
    }
}
