//! The kinds of targets, and which settings each of them has.
use super::Map;
use crate::{Result, fail};
use serde::Deserialize;
use std::collections::BTreeSet;
use toml::Spanned;

/// What becomes of a target's objects.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Library,
    Executable,
    /// A static library that Cargo builds.
    Cargo,
    /// A list of what another linker has to link.
    LinkList,
    /// A module that a program loads while it runs.
    Plugin,
}

/// How a kind is written, in a robin.toml and in messages.
struct Words {
    key: &'static str,
    one: &'static str,
    many: &'static str,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Library, Kind::Executable, Kind::Cargo, Kind::LinkList, Kind::Plugin];

    fn words(self) -> Words {
        let (key, one, many) = match self {
            Kind::Library => ("library", "library", "libraries"),
            Kind::Executable => ("executable", "executable", "executables"),
            Kind::Cargo => ("cargo", "cargo target", "cargo targets"),
            Kind::LinkList => ("link_list", "link list", "link lists"),
            Kind::Plugin => ("plugin", "plugin", "plugins"),
        };
        Words { key, one, many }
    }

    /// The table of a robin.toml that its targets are in.
    pub fn key(self) -> &'static str {
        self.words().key
    }

    /// Whether it brings libraries together, and so is nothing for others to depend on.
    pub fn is_linked(self) -> bool {
        LINKED.contains(&self)
    }

    /// What a target `name` leaves in a build's folder of outputs. `file` is its own setting of that name.
    fn output(self, name: &str, file: Option<&str>) -> String {
        match self {
            Kind::Library | Kind::Cargo => format!("lib{name}.a"),
            Kind::Executable => name.into(),
            Kind::LinkList => format!("{name}{}", crate::layout::LIST_ENDING),
            Kind::Plugin => file.map_or(format!("{name}.so"), String::from),
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.words().one)
    }
}

/// The table that a target comes from: its own, or that from which a rule made it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Declared {
    pub file: String,
    pub kind: String,
    pub name: String,
    /// What a rule takes for its `deps` if it has none.
    pub deps: Vec<String>,
}

pub struct Library {
    pub kind: Kind,
    pub declared: Declared,
    /// The folder of its robin.toml, relative to the root; empty at the root.
    pub dir: String,
    /// The robin.toml it came from, for messages.
    pub file: String,
    /// Whether it is a dependency's rather than the workspace's own.
    pub fetched: bool,
    pub settings: Settings,
}

impl Library {
    /// The file that it is in a build's folder of outputs, if it is called `name`.
    pub fn output(&self, name: &str) -> String {
        self.kind.output(name, self.settings.file.as_deref())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    Speed,
    Size,
    Debug,
}

/// What a library, a preset or a `when` block can say. Paths are relative to the root once loaded.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    #[serde(rename = "use")]
    pub use_: Vec<String>,
    /// For a library that is another one compiled again with other flags: which.
    pub variant_of: Option<String>,
    /// The platforms, profiles and builds that have this target. Empty for all.
    pub only: Vec<String>,
    pub sources: Vec<String>,
    /// Which of the sources it does not have after all, as written.
    pub exclude: Vec<String>,
    /// The files that each entry of `exclude` stands for.
    #[serde(skip)]
    pub excluded: Vec<Found>,
    pub flags: Vec<String>,
    pub cxx_flags: Vec<String>,
    pub c_flags: Vec<String>,
    pub defines: Vec<String>,
    pub include_dirs: Vec<String>,
    pub system_include_dirs: Vec<String>,
    pub deps: Vec<String>,
    pub private_deps: Vec<String>,
    pub compile_deps: Vec<String>,
    /// Libraries it needs when linking only.
    pub link_deps: Vec<String>,
    /// For executables: libraries of which it gets every object, also those that nothing calls.
    pub link_whole: Vec<String>,
    /// Given to the link of every executable that this is part of.
    pub link_flags: Vec<String>,
    /// Libraries of the system's, without the `lib` and the ending.
    pub system_libs: Vec<String>,
    pub optimize: Option<Intent>,
    /// How many C++ sources to compile as one. 0 or 1 compiles each by itself.
    pub unity: Option<usize>,
    /// For plugins: what the file is called, if it is not named like the target.
    pub file: Option<String>,
    /// For Cargo's targets: which package, if it is not named like the target, and how to build it.
    pub package: Option<String>,
    pub profile: Option<String>,
    pub features: Vec<String>,
    pub target: Option<String>,
    pub public: Public,
    pub files: Map<FileSettings>,
    #[serde(rename = "when")]
    pub(super) raw_when: Map<Spanned<toml::Table>>,
    #[serde(skip)]
    pub when: Vec<(When, Settings)>,
}

/// What an entry in a list of files stands for.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The entry, for messages.
    pub entry: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Public {
    pub defines: Vec<String>,
    pub include_dirs: Vec<String>,
    pub system_include_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FileSettings {
    pub flags: Vec<String>,
    pub defines: Vec<String>,
    pub optimize: Option<Intent>,
}

/// The one name a `when` block depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum When {
    /// A platform, profile or build.
    Name(String),
    Option {
        name: String,
        value: String,
    },
}

const COMPILED: &[Kind] = &[Kind::Library, Kind::Executable, Kind::Plugin];
/// Those whose dependents see what is public of them.
const SHARED: &[Kind] = &[Kind::Library, Kind::Cargo];
const LINKED: &[Kind] = &[Kind::Executable, Kind::Plugin, Kind::LinkList];

/// Where a setting may be, besides in a target of the right kind.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    /// Only there.
    Target,
    /// Also in presets.
    Preset,
    /// Also in presets and `when`.
    When,
    /// Also in presets and `when`, and in variants, which take all else from their originals.
    Variant,
}

struct Setting {
    name: &'static str,
    kinds: &'static [Kind],
    reach: Reach,
    is_given: fn(&Settings) -> bool,
}

/// Every setting that a target can have but `when`, which only groups others.
const SETTINGS: [Setting; 29] = {
    use Reach::{Preset, Target, Variant, When};
    const ALL: &[Kind] = &Kind::ALL;
    const fn of(kinds: &'static [Kind], name: &'static str, reach: Reach, is_given: fn(&Settings) -> bool) -> Setting {
        Setting { name, kinds, reach, is_given }
    }
    [
        of(ALL, "use", Preset, |s| !s.use_.is_empty()),
        of(&[Kind::Library], "variant_of", Target, |s| s.variant_of.is_some()),
        of(ALL, "only", Target, |s| !s.only.is_empty()),
        of(COMPILED, "sources", When, |s| !s.sources.is_empty()),
        of(COMPILED, "exclude", When, |s| !s.exclude.is_empty()),
        of(COMPILED, "flags", Variant, |s| !s.flags.is_empty()),
        of(COMPILED, "cxx_flags", Variant, |s| !s.cxx_flags.is_empty()),
        of(COMPILED, "c_flags", Variant, |s| !s.c_flags.is_empty()),
        of(COMPILED, "defines", Variant, |s| !s.defines.is_empty()),
        of(COMPILED, "include_dirs", When, |s| !s.include_dirs.is_empty()),
        of(COMPILED, "system_include_dirs", When, |s| !s.system_include_dirs.is_empty()),
        of(COMPILED, "optimize", Variant, |s| s.optimize.is_some()),
        of(COMPILED, "unity", When, |s| s.unity.is_some()),
        of(COMPILED, "files", When, |s| !s.files.is_empty()),
        of(ALL, "deps", When, |s| !s.deps.is_empty()),
        of(COMPILED, "private_deps", When, |s| !s.private_deps.is_empty()),
        of(COMPILED, "compile_deps", When, |s| !s.compile_deps.is_empty()),
        of(ALL, "link_deps", When, |s| !s.link_deps.is_empty()),
        of(LINKED, "link_whole", When, |s| !s.link_whole.is_empty()),
        of(ALL, "link_flags", When, |s| !s.link_flags.is_empty()),
        of(ALL, "system_libs", When, |s| !s.system_libs.is_empty()),
        of(SHARED, "public.defines", When, |s| !s.public.defines.is_empty()),
        of(SHARED, "public.include_dirs", When, |s| !s.public.include_dirs.is_empty()),
        of(SHARED, "public.system_include_dirs", When, |s| !s.public.system_include_dirs.is_empty()),
        of(&[Kind::Plugin], "file", Target, |s| s.file.is_some()),
        of(&[Kind::Cargo], "package", When, |s| s.package.is_some()),
        of(&[Kind::Cargo], "profile", When, |s| s.profile.is_some()),
        of(&[Kind::Cargo], "features", When, |s| !s.features.is_empty()),
        of(&[Kind::Cargo], "target", When, |s| s.target.is_some()),
    ]
};

#[cfg(test)]
impl Setting {
    /// Where else than in targets it may be, as the reference says it.
    fn places(&self) -> &'static str {
        match self.reach {
            Reach::Target => "",
            Reach::Preset => "presets",
            Reach::When => "presets, `when`",
            Reach::Variant => "presets, `when`, variants",
        }
    }
}

impl Setting {
    /// Such as "libraries, executables and plugins".
    fn owners(&self) -> String {
        if self.kinds.len() == Kind::ALL.len() {
            return "targets".into();
        }
        let names: Vec<&str> = self.kinds.iter().map(|kind| kind.words().many).collect();
        match names.split_last() {
            Some((last, [])) => last.to_string(),
            Some((last, others)) => format!("{} and {last}", others.join(", ")),
            None => String::new(),
        }
    }
}

impl Settings {
    /// These settings, and then those of each `when`.
    pub fn blocks(&self) -> impl Iterator<Item = &Settings> + Clone {
        std::iter::once(self).chain(self.when.iter().map(|(_, block)| block))
    }

    /// The sources that it leaves out itself, whatever its `when` blocks say.
    pub fn left_out(&self) -> BTreeSet<&String> {
        self.excluded.iter().flat_map(|found| &found.files).collect()
    }

    fn given(&self) -> impl Iterator<Item = &'static Setting> {
        SETTINGS.iter().filter(|setting| (setting.is_given)(self))
    }

    /// Fails if any of them means nothing in a target of this kind.
    pub fn check_target(&self, kind: Kind) -> Result<()> {
        for setting in self.when.iter().flat_map(|(_, block)| block.given()) {
            if matches!(setting.reach, Reach::Target | Reach::Preset) {
                fail!("`{}` cannot appear inside `when`", setting.name);
            }
        }
        for setting in self.blocks().flat_map(|block| block.given()) {
            if !setting.kinds.contains(&kind) {
                fail!("`{}` is for {}", setting.name, setting.owners());
            }
            if self.variant_of.is_some() && !matches!(setting.reach, Reach::Variant | Reach::Target) {
                let name = setting.name.split('.').next().unwrap_or_default();
                fail!("a variant cannot have a `{name}` of its own, only flags");
            }
        }
        if self.file.as_ref().is_some_and(|file| matches!(&file[..], "" | "." | "..") || file.contains(['/', '\\'])) {
            fail!("`file` is a name, not a path");
        }
        Ok(())
    }

    /// Fails if any of them, which are a preset's, means nothing in a target of this kind that uses it.
    pub fn check_user(&self, kind: Kind) -> Result<()> {
        match self.blocks().flat_map(|block| block.given()).find(|s| !s.kinds.contains(&kind)) {
            Some(setting) => fail!("`{}` is for {}", setting.name, setting.owners()),
            None => Ok(()),
        }
    }

    /// Fails if any of them, which are a preset's, means nothing in a platform or a profile that uses it.
    pub fn check_common(&self) -> Result<()> {
        const TAKEN: [&str; 6] = ["use", "flags", "cxx_flags", "c_flags", "defines", "link_flags"];
        match self.blocks().flat_map(|block| block.given()).find(|s| !TAKEN.contains(&s.name)) {
            Some(setting) => fail!("`{}` is for targets, not for platforms and profiles", setting.name),
            None => Ok(()),
        }
    }

    /// Fails if any of them means nothing in a preset.
    pub fn check_preset(&self) -> Result<()> {
        if let Some(setting) = self.blocks().flat_map(|block| block.given()).find(|s| s.reach == Reach::Target) {
            let tests = if setting.name == "only" { " and tests" } else { "" };
            fail!("`{}` is for {}{tests}", setting.name, setting.owners());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names that a table may have, as the parser lists them when it meets another.
    fn known<T: serde::de::DeserializeOwned + std::fmt::Debug>(table: &str) -> Vec<String> {
        let said = toml::from_str::<T>(table).unwrap_err().message().to_string();
        said.split('`').skip(3).step_by(2).map(String::from).collect()
    }

    #[test]
    fn every_setting_is_in_the_table() {
        let mut all = known::<Settings>("nonsense = 1");
        assert!(all.len() > 20, "{all:?}");
        all.retain(|name| !["when", "public"].contains(&&name[..]));
        all.extend(known::<Public>("nonsense = 1").iter().map(|name| format!("public.{name}")));
        let mut listed: Vec<&str> = SETTINGS.iter().map(|s| s.name).collect();
        all.sort();
        listed.sort();
        assert_eq!(all, listed);
    }

    /// The rows of the tables in a section of the reference, without their headings.
    fn rows(heading: &str) -> Vec<Vec<String>> {
        let text = include_str!("../../docs/manifest.md");
        let mut section = text.lines().skip_while(|line| *line != format!("## {heading}")).skip(1).peekable();
        assert!(section.peek().is_some(), "docs/manifest.md has no section {heading}");
        let section = section.take_while(|line| !line.starts_with("## "));
        let cells = |line: &str| line.trim_matches('|').split(" | ").map(|c| c.trim().to_string()).collect();
        section.filter(|line| line.starts_with("| `") && !line.starts_with("| `[")).map(cells).collect()
    }

    fn sorted(mut names: Vec<String>) -> Vec<String> {
        names.sort();
        names
    }

    #[test]
    fn the_reference_has_every_setting_of_targets() {
        let wanted = SETTINGS.iter().map(|s| {
            let owners = if s.kinds.len() == Kind::ALL.len() { "all".into() } else { s.owners() };
            format!("`{}` | {owners} | {}", s.name, s.places())
        });
        let there = rows("Targets").iter().map(|row| row[..3].join(" | ")).collect();
        assert_eq!(sorted(there), sorted(wanted.collect()));
        let text = include_str!("../../docs/manifest.md");
        for kind in Kind::ALL {
            assert!(text.contains(&format!("`[{}.", kind.key())), "{kind}");
        }
    }

    #[test]
    fn the_reference_has_every_other_field() {
        use super::super::{
            Build, Choice, Command, Fetch, Platform, Product, Profile, Std, TOP, Test, Tool, Toolchain,
        };
        const NONE: &str = "nonsense = 1";
        for (heading, fields) in [
            ("The root", TOP.map(String::from).to_vec()),
            ("Toolchains", known::<Toolchain>(NONE)),
            ("The standard library", known::<Std>(NONE)),
            ("Platforms", known::<Platform>(NONE)),
            ("Profiles", known::<Profile>(NONE)),
            ("Options", known::<Choice>(NONE)),
            ("Builds", known::<Build>(NONE)),
            ("Tools", known::<Tool>(NONE)),
            ("Dependencies", known::<Fetch>(NONE)),
            ("Commands", known::<Command>(NONE)),
            ("Products", known::<Product>(NONE)),
            ("Tests", known::<Test>(NONE)),
            ("Settings of single sources", known::<FileSettings>(NONE)),
        ] {
            let there = rows(heading).iter().map(|row| row[0].trim_matches('`').to_string()).collect();
            assert_eq!(sorted(there), sorted(fields), "{heading}");
        }
    }
}
