//! What Robin knows of each compiler: which commands to give it, and how to read what comes of them. The runner keeps
//! what is the same for all, such as the graph and the cache's keys. The only flags it writes itself are those that all
//! compilers share, such as `-I`.
//!
//! A key is made before anyone knows whether something has to run. So an operation has two steps: the first says which
//! arguments count, and the second makes the command, with the names of unfinished files in it.
use crate::cache::Cache;
use crate::files::{self, Files, Hash};
use crate::manifest::{CompilerName, Profile, Workspace};
use crate::process::{Cmd, Long, run};
use crate::resolve::Language;
use crate::scan::parse_depfile;
use crate::toolchain::Toolchain;
use crate::{Result, fail, layout};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod clang;
mod gcc;
pub mod gcm;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compiler {
    Clang,
    Gcc,
}

/// What a compiler needs to know to open a toolchain.
pub struct Opening<'a> {
    pub ws: &'a Workspace,
    pub name: &'a str,
    /// The toolchain's folder itself, which the workspace's link to it leads to by now.
    pub root: &'a Path,
    pub files: &'a Files,
    pub cache: &'a Cache,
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

/// What to link.
pub struct Link<'a> {
    /// Whether to make a plugin rather than a program.
    pub is_plugin: bool,
    /// The platform's and the profile's flags, as compiles get them too.
    pub platform_flags: &'a [String],
    /// Those for links alone.
    pub link_flags: &'a [String],
    /// In the order in which the linker is to read them.
    pub inputs: &'a [LinkInput],
    pub system_libs: &'a [&'a str],
}

/// An object or an archive.
pub struct LinkInput {
    pub path: String,
    /// Whether to link every object of an archive, also those that nothing calls.
    pub whole: bool,
}

/// What a compiler says of a link before it is made.
#[derive(Clone)]
pub struct AboutLink {
    /// The name of the linker, or its path if the compiler finds it. Links for which it is the same share the `Linker`.
    pub linker: String,
    /// Files that the compiler reads by itself, whether or not a flag names them.
    pub hidden_files: Vec<String>,
}

/// The program that a compiler links with.
pub struct Linker {
    /// Absolute, or relative to the root.
    pub path: String,
    /// What stands for its contents.
    pub id: Hash,
}

/// The arguments that count for a link.
pub struct LinkArguments {
    /// Those before the inputs, which may name files to read.
    pub flags: Vec<String>,
    /// All of them.
    pub all: Vec<String>,
}

/// The command of a link, and what it leaves. The paths are relative to the root.
pub struct Linking {
    pub cmd: Cmd,
    pub output: String,
    /// The list of the files it read, for `read_link_list`.
    pub list: String,
}

impl Compiler {
    pub fn of(name: &CompilerName) -> Compiler {
        match name {
            CompilerName::Clang => Compiler::Clang,
            CompilerName::Gcc { .. } => Compiler::Gcc,
        }
    }

    /// Fails if a build with this profile needs what the compiler cannot do, or cannot do on this system.
    pub fn check_can_build(self, profile: &Profile) -> Result<()> {
        match self {
            Compiler::Clang => Ok(()),
            Compiler::Gcc => gcc::check_can_build(profile, std::env::consts::OS),
        }
    }

    /// Whether a source can include a header of the standard library after it has imported a module.
    pub fn reads_headers_after_imports(self) -> bool {
        match self {
            Compiler::Clang => true,
            Compiler::Gcc => false,
        }
    }

    /// Finds the programs of a toolchain, what stands for their contents, and the flags for every compile.
    pub fn open(self, what: &Opening) -> Result<Toolchain> {
        match self {
            Compiler::Clang => clang::open(what),
            Compiler::Gcc => gcc::open(what),
        }
    }

    /// Flags for the standard library's own modules, whose names are reserved.
    pub fn std_flags(self) -> &'static [&'static str] {
        match self {
            Compiler::Clang => &["-Wno-reserved-module-identifier"],
            Compiler::Gcc => &[],
        }
    }

    /// Where the compiler can read a BMI.
    pub fn bmi(self, hash: Hash) -> String {
        layout::bmi(hash, self.bmi_ending())
    }

    pub fn bmi_ending(self) -> &'static str {
        match self {
            Compiler::Clang => clang::BMI,
            Compiler::Gcc => gcc::BMI,
        }
    }

    /// Whether editors read the BMIs that a build makes. If not, they make their own from the sources in a compilation
    /// database, which then has to list all of them.
    pub fn editors_read_bmis(self) -> bool {
        match self {
            Compiler::Clang => true,
            Compiler::Gcc => false,
        }
    }

    /// Fails if a scan found imports, which it `requires`, that no build of Robin's can have.
    pub fn check_requires(self, requires: &[String]) -> Result<()> {
        match self {
            Compiler::Clang => Ok(()),
            Compiler::Gcc => gcc::check_requires(requires),
        }
    }

    /// What may help whoever sees that a scan `said` this and failed.
    pub fn scan_hint(self, said: &str) -> Option<&'static str> {
        match self {
            Compiler::Clang => clang::scan_hint(said),
            Compiler::Gcc => gcc::scan_hint(said),
        }
    }

    /// What may help whoever sees that the compile of `source` `said` this and failed. If that is a batch, `batched` are
    /// the sources in it.
    pub fn compile_hint(self, said: &str, source: &str, batched: &[String]) -> Option<&'static str> {
        match self {
            Compiler::Clang => None,
            Compiler::Gcc => gcc::compile_hint(said, source, batched),
        }
    }
}

impl Toolchain {
    /// The folders it searches for headers when compiling with `flags`, those that do not exist included.
    pub fn search_folders(&self, flags: &[String], root: &Path) -> Result<Vec<String>> {
        // All compilers say it in the same words.
        let mut args = flags.to_vec();
        let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
        args.extend(["-v", "-fsyntax-only", "-x", "c++", nothing].map(String::from));
        let program = self.cxx.clone();
        let cmd = Cmd { program, args, cwd: root.into(), env: self.env.clone(), long: Long::File };
        let done = run(&cmd, root)?;
        let said = String::from_utf8_lossy(&done.stderr);
        if !done.ok {
            fail!("{} -v failed: {said}", self.cxx.display());
        }
        let missing =
            said.lines().filter_map(|l| l.strip_prefix("ignoring nonexistent directory \"")?.strip_suffix('"'));
        let listed =
            said.lines().skip_while(|l| !l.starts_with("#include \"...\"")).take_while(|l| *l != "End of search list.");
        let found = missing.chain(listed.filter_map(|l| l.strip_prefix(' ')));
        Ok(found.map(|f| files::normal(&f.replace('\\', "/"))).collect())
    }

    /// The manifest of the standard library that the platform's flags choose.
    pub fn std_manifest(&self, platform_flags: &[String], root: &Path, cache: &Cache) -> Result<String> {
        match self.compiler {
            Compiler::Clang => clang::std_manifest(self, platform_flags, root, cache),
            Compiler::Gcc => gcc::std_manifest(self, platform_flags, root),
        }
    }

    /// Fails if `flags`, which are not the toolchain's own, have one that only those can have.
    pub fn refuse_flags(&self, flags: &[String]) -> Result<()> {
        match self.compiler {
            Compiler::Clang => Ok(()),
            Compiler::Gcc => gcc::refuse_flags(flags),
        }
    }

    /// Whether `args` can name files that only the compiler can find.
    pub fn names_hidden_files(&self, args: &[String]) -> bool {
        match self.compiler {
            Compiler::Clang => false,
            Compiler::Gcc => gcc::names_specs(args),
        }
    }

    /// Whether `args`, for a compile, have to pass `check_compile`, which takes a moment.
    pub fn is_compile_in_doubt(&self, language: Language, args: &[String]) -> bool {
        match self.compiler {
            Compiler::Clang => false,
            Compiler::Gcc => gcc::is_compile_in_doubt(self, language, args),
        }
    }

    /// Fails if a compile with `args` could read files that it does not tell of. The answer holds for every source with
    /// these; `source` is one of them. The files that `args` have the compiler read have to be hashed before. The names
    /// of files that the compile would leave start with `aside`.
    pub fn check_compile(
        &self,
        language: Language,
        args: &[String],
        source: &str,
        aside: &str,
        root: &Path,
    ) -> Result<()> {
        match self.compiler {
            Compiler::Clang => Ok(()),
            Compiler::Gcc => gcc::check_compile(self, language, args, source, aside, root),
        }
    }

    /// `args` without those that name such files.
    pub fn without_hidden_files(&self, args: &[String]) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => args.to_vec(),
            Compiler::Gcc => gcc::without_specs(args),
        }
    }

    /// Those files, if the compiler gets `args` and nothing else that matters. The toolchain's own flags are not added.
    /// `scratch` is a folder for unfinished files.
    pub fn hidden_files(&self, args: &[String], root: &Path, scratch: &Path) -> Result<Vec<String>> {
        match self.compiler {
            Compiler::Clang => Ok(vec![]),
            Compiler::Gcc => gcc::specs_files(self, args, root, scratch),
        }
    }

    /// The arguments that count for a scan or a compile, if the build gives it `flags`.
    pub fn arguments(&self, language: Language, mut flags: Vec<String>) -> Vec<String> {
        let (first, last) = match self.compiler {
            Compiler::Clang => (&[][..], clang::language_flags(language)),
            Compiler::Gcc => (gcc::first_flags(language), gcc::language_flags(language)),
        };
        flags.splice(0..0, first.iter().map(|flag| flag.to_string()));
        flags.extend(last.iter().map(|flag| flag.to_string()));
        flags
    }

    /// The files that a scan or a compile says it read, from the contents of its list.
    pub fn read_list(&self, list: &str) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => parse_depfile(list),
            Compiler::Gcc => gcc::read_list(list),
        }
    }

    /// Scans `source`, given its `arguments`. The names of the files it leaves start with `aside`.
    pub fn scan(&self, args: &[String], source: &str, aside: &Path, root: &Path) -> Scanning {
        match self.compiler {
            Compiler::Clang => clang::scan(self, args, source, aside, root),
            Compiler::Gcc => gcc::scan(self, args, source, aside, root),
        }
    }

    /// Makes ready to compile. The names of the files that this and the command leave start with `aside`.
    pub fn compile(&self, what: &Compile, aside: &str, root: &Path) -> Result<Compiling> {
        match self.compiler {
            Compiler::Clang => Ok(clang::compile(self, what, aside, root)),
            Compiler::Gcc => gcc::compile(self, what, aside, root),
        }
    }

    /// Works on a new BMI before it is stored.
    pub fn finish_bmi(&self, file: &Path) -> Result<()> {
        match self.compiler {
            Compiler::Clang => Ok(()),
            Compiler::Gcc => gcc::finish_bmi(file),
        }
    }

    /// Puts `members` in the new archive `output`, or only their paths from there if it `is_thin`. All of them are in
    /// `folder`. They are all that counts.
    pub fn archive(&self, members: &[String], output: &str, is_thin: bool, folder: &Path) -> Cmd {
        // `q` adds without looking for members to replace, and `D` leaves out times and owners.
        let how = if is_thin { &["qcsD", "--thin", output][..] } else { &["qcsD", output] };
        let args = how.iter().map(|arg| arg.to_string()).chain(members.iter().cloned()).collect();
        match self.compiler {
            Compiler::Clang => clang::archive(self, args, folder),
            Compiler::Gcc => gcc::archive(self, args, folder),
        }
    }

    /// The archiver as a link list names it, beside the compiler. None for Clang: its lists stay as they were before there
    /// was another compiler, since tools link again when a list changes.
    pub fn listed_archiver(&self) -> Option<PathBuf> {
        match self.compiler {
            Compiler::Clang => None,
            Compiler::Gcc => Some(self.cxx.with_file_name(self.ar.file_name()?)),
        }
    }

    /// What only the compiler can tell of a link with the flags of `what`, whose inputs do not matter. `scratch` is a
    /// folder for unfinished files.
    pub fn about_link(&self, what: &Link, root: &Path, scratch: &Path) -> Result<AboutLink> {
        match self.compiler {
            Compiler::Clang => Ok(AboutLink { linker: clang::LINKER.into(), hidden_files: vec![] }),
            Compiler::Gcc => gcc::about_link(self, what, root, scratch),
        }
    }

    /// Reads the linker that `about_link` names.
    pub fn linker(&self, name: &str, root: &Path, files: &Files, cache: &Cache) -> Result<Linker> {
        match self.compiler {
            Compiler::Clang => clang::linker(self, name, root, files, cache),
            Compiler::Gcc => gcc::linker(self, name, root, files),
        }
    }

    pub fn link_arguments(&self, what: &Link, linker: &Linker) -> LinkArguments {
        match self.compiler {
            Compiler::Clang => clang::link_arguments(self, what, linker),
            Compiler::Gcc => gcc::link_arguments(self, what),
        }
    }

    /// Links, given all of `link_arguments`. The names of the files that the command leaves start with `aside`.
    pub fn link(&self, args: &[String], aside: &str, root: &Path) -> Linking {
        match self.compiler {
            Compiler::Clang => clang::link(self, args, aside, root),
            Compiler::Gcc => gcc::link(self, args, aside, root),
        }
    }

    /// The files that a link says it read, from the contents of its list.
    pub fn read_link_list(&self, list: &[u8]) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => clang::read_link_list(list),
            Compiler::Gcc => gcc::read_link_list(list),
        }
    }

    /// Those of a compile's `args` that are in the commands of a compilation database.
    pub fn database_arguments(&self, args: &[String]) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => args.to_vec(),
            Compiler::Gcc => gcc::database_arguments(args),
        }
    }

    /// The flags that such a command has besides, for a source that `provides` a module.
    pub fn database_flags(&self, provides: Option<&str>) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => vec![],
            Compiler::Gcc => gcc::database_flags(provides),
        }
    }

    /// The command that a compilation database has for a source, with the compiler first.
    pub fn database_entry(&self, what: &Compile, output: &str) -> Vec<String> {
        match self.compiler {
            Compiler::Clang => clang::database_entry(self, what, output),
            Compiler::Gcc => gcc::database_entry(self, what, output),
        }
    }
}
