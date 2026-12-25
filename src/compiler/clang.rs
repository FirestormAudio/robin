//! Clang, with the scanner and the archiver that come with it.
use super::Scanning;
use crate::process::{Cmd, Long};
use crate::resolve::Language;
use crate::toolchain::Toolchain;
use std::path::Path;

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
