//! Clang, with the scanner and the archiver that come with it.
use super::{Compile, Compiler, Compiling, Link, LinkArguments, Linker, Linking, Scanning};
use crate::cache::Cache;
use crate::files::{Files, Hash};
use crate::process::{Cmd, Long};
use crate::resolve::{Language, link as toolchain_link};
use crate::scan::parse_depfile;
use crate::toolchain::{Toolchain, libraries, text, xcrun};
use crate::{Result, fail};
use std::path::Path;

/// How the name of a BMI ends.
pub const BMI: &str = "pcm";

/// A Mac's own linker is the one that knows its systems best.
pub const LINKER: &str = if cfg!(target_os = "macos") { "ld" } else { "ld.lld" };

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
}
