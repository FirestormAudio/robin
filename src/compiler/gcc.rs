//! GCC, which scans by itself. `g++` is only a driver: it starts the programs that do the work.
use super::{AboutLink, Compile, Compiler, Compiling, Link, LinkArguments, Linker, Linking, Opening, Scanning, gcm};
use crate::files::{self, Files, Hash};
use crate::flags::{TAKES_VALUE, refuse_indirect};
use crate::manifest::Profile;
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
/// shared libraries that the compilers load, such as GMP, do not count.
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

/// Those of them that come with GNU binutils, which have shared libraries of their own.
const BINUTILS: [&str; 2] = ["-print-prog-name=as", "-print-prog-name=ar"];

/// Has the driver tell about itself and what it would start, and start nothing. `-v` would link, if there is a flag for
/// the linker.
const ABOUT: &str = "-###";

/// The variable that names the file which says where modules are. As a flag, that would be written into every object
/// with `-g`, and the file has another name in every run.
const MAPPER: &str = "CXX_MODULE_MAPPER";

/// Keeps rules about modules out of the list of files. Only C++ knows the flag.
const PLAIN_LIST: &str = "-Mno-modules";

/// Keeps GCC from precompiled headers. It would take `x.h.gch` for `x.h` without a look at whether that has changed
/// since, and list neither of them. It does so only for the first file that is included, so an empty one comes before
/// all others, those of the user's own `-imacros` too. It leaves no trace but its name, and that only with `-g3`.
const NO_PRECOMPILED: [&str; 2] = ["-imacros", "/dev/null"];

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
    // A `-B` among them says where to look for programs.
    let chosen = chosen_flags(ws, name, cache)?;
    // Asked in every build: the answers can change when the driver does not, such as when a program is put where it
    // looks first. Side by side, the questions take some 10 ms.
    let ask = |question: &str| -> Result<Done> {
        let args = as_named.iter().map(|flag| flag.to_string()).chain(chosen.iter().cloned());
        let args = args.chain([question.to_string()]).collect();
        let cmd = Cmd { program: driver.clone(), args, cwd: ws.root.clone(), env: env.clone(), long: Long::Direct };
        answer(&cmd, &ws.root)
    };
    let (about, parts) = std::thread::scope(|scope| {
        let ask = &ask;
        let parts = PARTS.map(|(question, _)| scope.spawn(move || ask(question)));
        (ask(ABOUT), parts.map(|part| part.join().expect("asking does not panic")))
    });
    let about = about?;
    let about = String::from_utf8_lossy(&about.stderr);
    check_version(&about).map_err(|e| Error(format!("{} is {e}", driver.display())))?;

    let hash = |path: &Path| -> Result<String> { Ok(files.hash(text(path)?)?.to_string()) };
    let mut id = vec!["gcc".to_string(), hash(&driver)?, hash(&ar)?];
    let mut binutils = Vec::new();
    for ((question, is_needed), part) in PARTS.iter().zip(parts) {
        let part = String::from_utf8_lossy(&part?.stdout).trim().to_string();
        // Only a name means the program of that name on PATH. The others can be relative, by a relative `-B`.
        let is_found = part.contains('/');
        let part = if is_found { ws.root.join(part) } else { bin.join(part) };
        // On PATH, one that cannot be run is passed over for the next.
        if (is_found && part.is_file()) || can_run(&part) {
            id.extend([question.to_string(), hash(&part)?]);
            if BINUTILS.contains(question) {
                binutils.push(part);
            }
        } else if *is_needed {
            fail!("there is no {}, which {} starts", part.display(), driver.display());
        }
    }
    let folders = [root.join("lib"), root.join("lib64")];
    let mut loaded = libraries(&["libbfd", "libopcodes"], &folders, &binutils);
    // Those load one more. To search them for its name takes longer than to count each version that is there.
    loaded.extend(libraries(&["libsframe"], &folders, &[]));
    for library in &loaded {
        id.push(hash(library)?);
    }
    let mut reads_unnamed_files = false;
    for specs in read_specs(&about) {
        id.extend(["specs".to_string(), hash(&ws.root.join(specs))?]);
        reads_unnamed_files = true;
    }
    let id = Hash::of(&id.iter().map(|part| part.as_bytes()).collect::<Vec<_>>());

    let mut base_flags: Vec<String> = as_named.iter().map(|flag| flag.to_string()).collect();
    base_flags.push("-ffile-prefix-map=/proc/self/cwd=.".into());
    // It would otherwise resolve the paths of the standard library's headers, if that makes them shorter.
    base_flags.push("-fno-canonical-system-headers".into());
    base_flags.extend(chosen);
    let cxx = linked.unwrap_or(driver);
    Ok(Toolchain {
        name: name.into(),
        compiler: Compiler::Gcc,
        id,
        scanner: cxx.clone(),
        cxx,
        ar,
        base_flags,
        reads_unnamed_files,
        env,
    })
}

/// The libraries that `programs` load, and those that these load in turn, as libbfd does libsframe.
fn loaded(names: &[&str], folders: &[PathBuf], mut programs: Vec<PathBuf>) -> Vec<PathBuf> {
    programs.extend(libraries(names, folders, &programs));
    libraries(names, folders, &programs)
}

fn version(about: &str) -> Option<&str> {
    about.lines().find_map(|line| line.strip_prefix("gcc version ")?.split(' ').next())
}

/// `about` is what the driver says of itself.
fn check_version(about: &str) -> Result<()> {
    let Some(version) = version(about) else {
        fail!("no GCC:\n{}", about.trim_end());
    };
    let mut numbers = version.split('.').map(|number| number.parse::<u32>().unwrap_or(0));
    if (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) < OLDEST {
        fail!("GCC {version}; Robin needs GCC {}.{} or newer", OLDEST.0, OLDEST.1);
    }
    Ok(())
}

/// The specs files that the driver says it reads, those that others include among them. It says so if `ABOUT` is among
/// its arguments. Those for a link, such as the one of `-fopenmp`, are only there if the arguments have an input.
pub fn read_specs(about: &str) -> impl Iterator<Item = &str> {
    about.lines().filter_map(|line| line.strip_prefix("Reading specs from "))
}

/// Whether one of `args` names a specs file, or a file with more arguments, which can.
pub fn names_specs(args: &[String]) -> bool {
    let starts = ["-specs", "--specs", "@"];
    args.iter().any(|arg| starts.iter().any(|start| arg.starts_with(start)))
}

/// `args` without those that name specs files.
pub fn without_specs(args: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "-specs" || arg == "--specs" {
            args.next();
        } else if !arg.starts_with("-specs=") && !arg.starts_with("--specs=") {
            kept.push(arg.clone());
            if TAKES_VALUE.contains(&arg.as_str()) {
                kept.extend(args.next().cloned());
            }
        }
    }
    kept
}

/// The specs files that the driver reads if it gets `args`, which have to be all that it will get except for inputs and
/// outputs: `--sysroot` and `-B`, for two, say where it looks. Arguments that are too long go into a file in `scratch`.
pub fn specs_files(toolchain: &Toolchain, args: &[String], root: &Path, scratch: &Path) -> Result<Vec<String>> {
    // First, since the last of the others may lack its value.
    let question = std::iter::once(ABOUT.to_string()).chain(args.iter().cloned()).collect();
    let done = run(&command(toolchain, question, root), scratch)?;
    let about = String::from_utf8_lossy(&done.stderr);
    // Without an input it can fail, but it has read them all by the time it tells its version. It does not tell that if
    // `args` have a question of their own, such as `-print-file-name=`.
    if !done.ok && version(&about).is_none() {
        fail!("{} cannot read its specs files:\n{}", toolchain.cxx.display(), about.trim_end());
    }
    Ok(read_specs(&about).map(String::from).collect())
}

/// Only a specs file can get in the way of `NO_PRECOMPILED`: all other flags come after it.
pub fn is_compile_in_doubt(toolchain: &Toolchain, language: Language, args: &[String]) -> bool {
    !first_flags(language).is_empty() && (toolchain.reads_unnamed_files || names_specs(args))
}

/// Fails if a specs file could have the compiler read something before the empty file of `NO_PRECOMPILED`, or keep that
/// from it. A file can do so for some sources only, or only in a scan, so one that names the flag at all is refused.
/// What the driver would run shows whether one replaces the rule that passes the empty file on.
///
/// The files have to be hashed before this, so that a later change of their text is noticed.
pub fn check_compile(
    toolchain: &Toolchain,
    language: Language,
    args: &[String],
    source: &str,
    aside: &str,
    root: &Path,
) -> Result<()> {
    let mut question = compile_arguments(args, language, source, true, aside).args;
    question.insert(0, ABOUT.into());
    // From a file, it could pass some of them on in another, and not show them.
    let cmd = Cmd { long: Long::Direct, ..working_command(toolchain, question, folder(aside), root) };
    let done = run(&cmd, root)?;
    let said = String::from_utf8_lossy(&done.stderr);
    let files: Vec<&str> = read_specs(&said).collect();
    let mut refused = Vec::new();
    for file in &files {
        let text = std::fs::read(root.join(file))
            .map_err(|e| Error(format!("toolchain `{}`: cannot read the specs file {file}: {e}", toolchain.name)))?;
        if may_change_macros(&String::from_utf8_lossy(&text)) {
            refused.push(*file);
        }
    }
    if refused.is_empty() {
        if !done.ok {
            fail!("toolchain `{}`: GCC does not compile with these flags:\n{}", toolchain.name, errors(&said));
        }
        // The first command that gets the source is the one that preprocesses it.
        let command = shown_commands(&said).find(|args| args.iter().any(|arg| arg == source));
        if command.is_some_and(|args| args.windows(2).any(|pair| pair == NO_PRECOMPILED)) {
            return Ok(());
        }
        refused = files;
    }
    fail!(
        "toolchain `{}`: with the specs file {}, GCC could take a precompiled header without a look at whether the \
         header has changed since; take out what it says of `-imacros`, each `@file`, or what replaces GCC's own rules \
         for the preprocessor, and put flags for it in `flags` in robin.toml",
        toolchain.name,
        refused.join(", ")
    )
}

/// Whether the text of a specs file has something that can add an `-imacros` or take one away, whatever the conditions
/// around it.
fn may_change_macros(text: &str) -> bool {
    const NAME: &str = "imacros";
    let word = |rest: &str| -> String { rest.chars().take_while(char::is_ascii_alphanumeric).collect() };
    // The compiler also knows the long name by its start.
    let is_short = |(at, sign): (usize, &str)| {
        let word = word(&text[at + sign.len()..]);
        word.len() > 1 && NAME.starts_with(&word)
    };
    // `%<i*` takes away all flags that start so.
    let takes_away = |(at, sign): (usize, &str)| {
        let rest = &text[at + sign.len()..];
        let word = word(rest);
        rest[word.len()..].starts_with('*') && NAME.starts_with(&word)
    };
    // The compiler takes more flags from an `@file`. At the start of a line, it is the ending of a source's name.
    let names_file = |(at, _): (usize, &str)| text[..at].ends_with([' ', '\t', ':', '}']);
    text.contains(NAME)
        || text.match_indices("--").any(is_short)
        || text.match_indices("%<").chain(text.match_indices("%>")).any(takes_away)
        || text.match_indices('@').any(names_file)
}

/// Refuses a flag that says where GCC's programs are, since those have to be known before anything else is.
pub fn refuse_flags(flags: &[String]) -> Result<()> {
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        if flag.starts_with("-B") || flag == "--prefix" || flag.starts_with("--prefix=") {
            fail!("the flag `{flag}` can give GCC other programs; put it in the toolchain's `flags`");
        }
        if TAKES_VALUE.contains(&flag.as_str()) {
            flags.next();
        }
    }
    Ok(())
}

/// Asks GCC for the manifest of its library, which can be another one for each processor.
pub fn std_manifest(toolchain: &Toolchain, platform_flags: &[String], root: &Path) -> Result<String> {
    const NAME: &str = "libstdc++.modules.json";
    let mut args = toolchain.base_flags.clone();
    args.extend(platform_flags.iter().cloned());
    args.push(format!("-print-file-name={NAME}"));
    let found = ask(toolchain, args, root)?;
    // Only its name means that there is none.
    if !found.contains('/') || !root.join(&found).is_file() {
        fail!("toolchain `{}`: GCC finds no {NAME}; name one with std.manifest", toolchain.name);
    }
    by_link(&toolchain.name, &root.join(found), root)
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

/// A command that leaves files if it is stopped, as the driver's programs hand their work on in some. They go into
/// `scratch`, which the next run clears. No output tells of that folder, so no key has it.
fn working_command(toolchain: &Toolchain, args: Vec<String>, scratch: &Path, root: &Path) -> Cmd {
    let mut cmd = command(toolchain, args, root);
    cmd.env.insert("TMPDIR".into(), scratch.display().to_string());
    cmd
}

/// The folder that `aside` starts the names of files in.
fn folder(aside: &str) -> &Path {
    Path::new(aside).parent().expect("it is in the scratch folder")
}

/// Those that have to come before all others.
pub fn first_flags(language: Language) -> &'static [&'static str] {
    match language {
        // With `-fmodules`, it takes no precompiled header.
        Language::Cxx => &[],
        Language::C | Language::PreprocessedAsm => &NO_PRECOMPILED,
        Language::Asm => &[],
    }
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

/// Leaves out the empty file, which is no input.
pub fn read_list(list: &str) -> Vec<String> {
    let mut files = parse_depfile(list);
    files.retain(|file| file != NO_PRECOMPILED[1]);
    files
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

/// A scan cannot have a map, since GCC wants every import in it. Without one, it takes a header for a module if it
/// finds that in its own folder, and then does not list what the header reads.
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

/// All arguments of a compile, and the files that it leaves by them.
struct CompileArguments {
    args: Vec<String>,
    object: Option<String>,
    depfile: Option<String>,
}

fn compile_arguments(
    args: &[String],
    language: Language,
    source: &str,
    makes_object: bool,
    aside: &str,
) -> CompileArguments {
    let object = makes_object.then(|| format!("{aside}.o"));
    let depfile = (language != Language::Asm).then(|| format!("{aside}.d"));
    let mut args = args.to_vec();
    // Names that have to be unique, such as those that `-flto` makes up, are random otherwise.
    args.push(format!("-frandom-seed={source}"));
    match &object {
        None => args.extend(["-fmodule-only", "-c", source].map(String::from)),
        Some(object) => args.extend(["-c", source, "-o", object].map(String::from)),
    }
    if let Some(depfile) = &depfile {
        args.extend(["-MD", "-MT", "x", "-MF", depfile].map(String::from));
    }
    if language == Language::Cxx {
        args.push(PLAIN_LIST.into());
    }
    CompileArguments { args, object, depfile }
}

pub fn compile(toolchain: &Toolchain, what: &Compile, aside: &str, root: &Path) -> Result<Compiling> {
    let named = |ending: &str| format!("{aside}.{ending}");
    let bmi = what.provides.map(|_| named(BMI));
    let CompileArguments { args, object, depfile } =
        compile_arguments(what.args, what.language, what.source, what.object, aside);
    let mut own = Vec::new();
    let mut cmd = working_command(toolchain, args, folder(aside), root);
    if what.language == Language::Cxx {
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
    // It passes on arguments from a file in another one.
    Cmd { program: toolchain.ar.clone(), ..working_command(toolchain, args, folder, folder) }
}

/// The errors in what GCC `said` with `ABOUT`. The rest is about GCC itself.
fn errors(said: &str) -> String {
    let errors: Vec<&str> = said.lines().filter(|line| line.contains("error: ")).collect();
    if errors.is_empty() { said.trim_end().to_string() } else { errors.join("\n") }
}

/// What GCC says of a link with `flags`: what it reads, where it looks and the command that it would run.
fn ask_of_link(toolchain: &Toolchain, flags: &[String], root: &Path, scratch: &Path) -> Result<String> {
    // With the first it runs nothing. The object does not have to be there.
    let args = [ABOUT].into_iter().chain(flags.iter().map(String::as_str)).chain(["x.o"]).map(String::from).collect();
    // If it got them in a file, it would pass some of them on in another, and not show them.
    let done = run(&Cmd { long: Long::Direct, ..working_command(toolchain, args, scratch, root) }, root)?;
    let said = String::from_utf8_lossy(&done.stderr);
    if said.contains("because linking not done") {
        fail!("GCC does not link");
    }
    if !done.ok {
        fail!("{}", errors(&said));
    }
    Ok(said.into_owned())
}

/// Finds the linker that GCC starts for a link, and the specs files, of which it reads some only to link. GCC is asked in
/// every build that links: the answer can change though the driver does not, as when a linker comes to be in a folder
/// that it searches first.
pub fn about_link(toolchain: &Toolchain, what: &Link, root: &Path, scratch: &Path) -> Result<AboutLink> {
    let flags = link_flags(toolchain, what);
    let find = || -> Result<AboutLink> {
        let said = ask_of_link(toolchain, &flags, root, scratch)?;
        let hidden_files = read_specs(&said).map(String::from).collect();
        Ok(AboutLink { linker: find_linker(toolchain, &said, root)?, hidden_files })
    };
    find().map_err(|e| Error(format!("toolchain `{}`: a link with the flags {}: {e}", toolchain.name, flags.join(" "))))
}

/// Whether GCC would start `program`. It passes over a file that cannot be run, and looks for another.
fn can_run(program: &Path) -> bool {
    program.is_file() && files::is_executable(program, true)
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
    let is_there = |path: &String| can_run(&root.join(path));

    // One that GCC was built for comes before all others.
    let built_for = told("Configured with: ").and_then(|all| all.split(' ').find_map(|o| o.strip_prefix("--with-ld=")));
    if let Some(built_for) = built_for {
        let ending = name.strip_prefix("ld").unwrap_or_default();
        if let Some(found) = [format!("{built_for}{ending}"), built_for.to_string()].into_iter().find(is_there) {
            return Ok(found);
        }
    }
    let folders = told("COMPILER_PATH=").unwrap_or_default().split(':').filter(|folder| !folder.is_empty());
    let names = FIRST_LINKERS.into_iter().chain([name.as_str()]);
    let mut places = names.flat_map(|name| folders.clone().map(move |folder| format!("{folder}{name}")));
    if let Some(found) = places.find(is_there) {
        return Ok(found);
    }
    // Then come the folders of PATH, where the toolchain's is first.
    let in_bin = |name: &str| format!("{}/bin/{name}", link_to(&toolchain.name, "root"));
    if !LINKERS_FOR_ALL.contains(&name.as_str())
        && let Some(target) = told("Target: ")
    {
        let own = format!("{target}-{name}");
        let is_on_path =
            std::env::split_paths(&toolchain.env["PATH"]).any(|folder| can_run(&root.join(folder).join(&own)));
        // A compiler for the machine itself takes the other one, though this may be there too.
        if is_on_path && ask(toolchain, vec!["-dumpspecs".into()], root)?.contains("*cross_compile:\n1") {
            return Ok(in_bin(&own));
        }
    }
    Ok(in_bin(&name))
}

/// The arguments of the last command that GCC shows with `-###`.
fn shown_command(said: &str) -> Option<Vec<String>> {
    shown_commands(said).last()
}

/// The arguments of each such command. It follows a space at the start of a line, and has an argument in quotes if that
/// is not plain.
fn shown_commands(said: &str) -> impl Iterator<Item = Vec<String>> {
    let starts = said.match_indices("\n ").map(|(at, _)| &said[at + 1..]);
    starts.map(shown_arguments).filter(|args| !args.is_empty())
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

/// Reads the linker at `path`, which `about_link` gave.
pub fn linker(toolchain: &Toolchain, path: &str, root: &Path, files: &Files) -> Result<Linker> {
    let program = root.join(path);
    if !can_run(&program) {
        fail!("toolchain `{}`: there is no {path} to link with, or it cannot be run", toolchain.name);
    }
    let mut parts = vec![program];
    // Libraries that are not beside it do not count, such as Debian's libbfd.
    if let Some(home) = real(&parts[0])?.parent().and_then(Path::parent)
        && !WHOLE_LINKERS.iter().any(|name| path.ends_with(name))
    {
        let folders = [home.join("lib"), home.join("lib64")];
        parts.extend(loaded(&LINKER_LIBRARIES, &folders, parts.clone()));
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
    Linking { cmd: working_command(toolchain, args, folder(aside), root), output, list }
}

pub fn read_link_list(list: &[u8]) -> Vec<String> {
    parse_depfile(&String::from_utf8_lossy(list))
}

/// Without a map of modules: no editor reads GCC's BMIs, and those that build modules find them by their sources. They
/// do that with Clang, so the flags are such that it can.
/// Those of `args` that editors can use.
pub fn database_arguments(args: &[String]) -> Vec<String> {
    // To Clang, the first asks for modules made of headers, which fails for the C library's. It needs none for others.
    // It does not know the second, for which clang-tidy fails.
    let left_out = ["-fmodules", "-fno-canonical-system-headers"];
    let given = args.strip_prefix(&NO_PRECOMPILED.map(String::from)).unwrap_or(args);
    given.iter().filter(|arg| !left_out.contains(&arg.as_str())).cloned().collect()
}

/// What editors need besides, for a source that `provides` a module.
pub fn database_flags(provides: Option<&str>) -> Vec<String> {
    if !provides.is_some_and(|module| module == "std" || module.starts_with("std.")) {
        return vec![];
    }
    // With `-Werror`, clangd would give up on the module. GCC does not mind a `-Wno-` that it does not know.
    Compiler::Clang.std_flags().iter().map(|flag| flag.to_string()).collect()
}

pub fn database_entry(toolchain: &Toolchain, what: &Compile, output: &str) -> Vec<String> {
    let mut args = vec![toolchain.cxx.display().to_string()];
    args.extend(database_arguments(what.args));
    args.extend(database_flags(what.provides));
    args.extend(["-c", what.source, "-o", output].map(String::from));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_their_numbers() {
        let check = |version: &str| check_version(&format!("Target: x\ngcc version {version} (GCC) \n"));
        for good in ["16.1.0", "16.2.1 20261122", "17.0.1", "100.1.0"] {
            check(good).unwrap();
        }
        for old in ["16.0.1", "9.5.0", "4.9.4", "none"] {
            assert!(check(old).is_err(), "{old}");
        }
        assert!(check_version("clang version 23.1.7\n").is_err());
    }

    #[test]
    fn only_flags_of_gcc_itself_name_folders_of_programs() {
        let refuse = |flags: &[&str]| refuse_flags(&flags.iter().map(|flag| flag.to_string()).collect::<Vec<_>>());
        for flags in [&["-Bown"][..], &["-B", "own"], &["--prefix=own"], &["-Xlinker", "x", "--prefix", "own"]] {
            assert!(refuse(flags).is_err(), "{flags:?}");
        }
        for flags in [&["-Xlinker", "-Bstatic"][..], &["-Wl,-Bstatic"], &["-b", "-fno-PIC"]] {
            refuse(flags).unwrap();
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

    #[test]
    fn reads_the_command_that_gcc_would_run() {
        let said = "Target: x\nCOLLECT_GCC_OPTIONS='-D' 'A= \"'\n /a/as -o \"b c\"\n \
                    \"/a+b/collect2\" \"\" -m elf \"a \\\"b\\\\ \\$c\nd\" \"-fuse-ld=lld\" x.o\nCOLLECT_GCC_OPTIONS='-g'\n";
        let args = ["/a+b/collect2", "", "-m", "elf", "a \"b\\ $c\nd", "-fuse-ld=lld", "x.o"];
        assert_eq!(shown_command(said).unwrap(), args);
        assert_eq!(shown_command("Target: x\nCOLLECT_GCC_OPTIONS='-g'\n"), None);
    }

    #[test]
    fn finds_what_a_specs_file_can_do_to_the_empty_file() {
        for text in [
            "*cpp:\n+ %{E:-imacros a.h}",
            "--imacros=a.h",
            "%{MD:--im a.h}",
            "--imac\ta.h",
            "%<imacros",
            "%{E:%<imacros*}",
            "%<i*",
            "%<im* x",
            "%<*",
            "%>imac*",
            "%{MD:@more.txt}",
            "-DX @more.txt",
        ] {
            assert!(may_change_macros(text), "{text}");
        }
        for text in
            ["--image-base=0", "--i", "%<i", "%<include*", "%{i*:-DI}", "%<m*", "@c:\ncc1 %i", "%@{I*&F*}", "%:x(--)"]
        {
            assert!(!may_change_macros(text), "{text}");
        }
    }
}
