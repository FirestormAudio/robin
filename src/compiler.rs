//! What Robin knows of each compiler: which commands to give it, and how to read what comes of them. The runner keeps
//! what is the same for all, such as the graph and the cache's keys, and adds no flags of its own.
//!
//! A key is made before anyone knows whether something has to run. So an operation has two steps: the first says which
//! arguments count, and the second makes the command, with the names of unfinished files in it.
use crate::Result;
use crate::files::Hash;
use crate::layout;
use crate::process::Cmd;
use crate::resolve::Language;
use crate::toolchain::Toolchain;
use std::collections::BTreeMap;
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

/// What to compile.
pub struct Compile<'a> {
    /// Those that count.
    pub args: &'a [String],
    pub source: &'a str,
    pub language: Language,
    /// Whether to make an object. If not, only the BMI is wanted.
    pub object: bool,
    /// The module that it is the interface of, which has a BMI.
    pub provides: Option<&'a str>,
    /// Every module that it can reach, with its BMI.
    pub modules: &'a BTreeMap<String, Hash>,
}

/// The command of a compile, and what it leaves. The paths are relative to the root.
pub struct Compiling {
    pub cmd: Cmd,
    pub object: Option<String>,
    pub bmi: Option<String>,
    /// The list of the files it read, if it makes one.
    pub depfile: Option<String>,
    /// Files that were written for this compile alone, and are no inputs though it reads them.
    pub own: Vec<String>,
}

impl Compiler {
    /// Where the compiler can read a BMI.
    pub fn bmi(self, hash: Hash) -> String {
        layout::bmi(hash, self.bmi_ending())
    }

    pub fn bmi_ending(self) -> &'static str {
        match self {
            Compiler::Clang => clang::BMI,
        }
    }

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

    /// Makes ready to compile. The names of the files that this and the command leave start with `aside`.
    pub fn compile(&self, what: &Compile, aside: &str, root: &Path) -> Result<Compiling> {
        match self.compiler {
            Compiler::Clang => Ok(clang::compile(self, what, aside, root)),
        }
    }

    /// Works on a new BMI before it is stored.
    pub fn finish_bmi(&self, _file: &Path) -> Result<()> {
        match self.compiler {
            Compiler::Clang => Ok(()),
        }
    }

    /// Puts `members` in the new archive `output`. All of them are in `folder`. They are all that counts.
    pub fn archive(&self, members: &[&str], output: &str, folder: &Path) -> Cmd {
        match self.compiler {
            Compiler::Clang => clang::archive(self, members, output, folder),
        }
    }

    /// The command that a compilation database has for a source, with the compiler first.
    pub fn database_entry(&self, what: &Compile, output: &str) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => clang::database_entry(self, what, output),
        }
    }
}
