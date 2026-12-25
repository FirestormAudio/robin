//! What Robin knows of each compiler: which commands to give it, and how to read what comes of them. The runner keeps
//! what is the same for all, such as the graph and the cache's keys, and adds no flags of its own.
//!
//! A key is made before anyone knows whether something has to run. So an operation has two steps: the first says which
//! arguments count, and the second makes the command, with the names of unfinished files in it.
use crate::process::Cmd;
use crate::resolve::Language;
use crate::toolchain::Toolchain;
use std::path::{Path, PathBuf};

mod clang;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compiler {
    Clang,
}

/// The command of a scan, and what it leaves.
pub struct Scanning {
    pub cmd: Cmd,
    /// The file with the answer, in the format P1689. None if that is on standard output.
    pub answer: Option<PathBuf>,
    /// The list of the files it read.
    pub depfile: PathBuf,
}

impl Compiler {
    /// What may help whoever sees that a scan `said` this and failed.
    pub fn scan_hint(self, said: &str) -> Option<&'static str> {
        match self {
            Compiler::Clang => clang::scan_hint(said),
        }
    }
}

impl Toolchain {
    /// The arguments that count for a scan or a compile, if the build gives it `flags`.
    pub fn arguments(&self, language: Language, mut flags: Vec<String>) -> Vec<String> {
        let own = match self.compiler {
            Compiler::Clang => clang::language_flags(language),
        };
        flags.extend(own.iter().map(|flag| flag.to_string()));
        flags
    }

    /// Scans `source`, given its `arguments`. The names of the files it leaves start with `aside`.
    pub fn scan(&self, args: &[String], source: &str, aside: &Path, root: &Path) -> Scanning {
        match self.compiler {
            Compiler::Clang => clang::scan(self, args, source, aside, root),
        }
    }
}
