//! Clang, with the scanner and the archiver that come with it.
use super::{Compile, Compiler, Compiling, Scanning};
use crate::process::{Cmd, Long};
use crate::resolve::Language;
use crate::toolchain::Toolchain;
use std::path::Path;

/// How the name of a BMI ends.
pub const BMI: &str = "pcm";

/// What makes clang take any file for a module's interface.
const MODULE: [&str; 2] = ["-x", "c++-module"];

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
