//! What a build database says: which sources make up each target, and which modules each of them can import. The format
//! is that of P2977R2, https://www.open-std.org/jtc1/sc22/wg21/docs/papers/2024/p2977r2.html.
//!
//! A set is a library with one set of flags that its BMIs share with their importers. Whoever imports a module gets it
//! with their own flags, so a set sees those of other libraries that have the same flags as itself.
use super::*;
use crate::resolve::Library;
use serde_json::Value;

const VERSION: u32 = 1;
/// The library of the standard library's modules.
const STD: &str = "std";

#[derive(Serialize)]
struct File {
    version: u32,
    revision: u32,
    sets: Vec<Set>,
}

/// Only what the paper has, since a reader may refuse anything else.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Set {
    name: Option<String>,
    family_name: String,
    #[serde(default)]
    visible_sets: Vec<String>,
    /// The flags that matter to importers, with those that the toolchain gives every C++ source.
    baseline_arguments: Vec<String>,
    translation_units: Vec<TranslationUnit>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct TranslationUnit {
    pub source: String,
    pub language: String,
    pub arguments: Vec<String>,
    #[serde(default)]
    pub local_arguments: Vec<String>,
    #[serde(default)]
    pub work_directory: String,
    #[serde(default)]
    pub object: String,
    #[serde(default)]
    pub private: bool,
    /// The module, and the path of its BMI.
    #[serde(default)]
    pub provides: BTreeMap<String, String>,
    #[serde(default)]
    pub requires: Vec<String>,
}

/// A library, and the start of a context's hash.
type Key = (String, String);

#[derive(Default)]
struct Content {
    baseline: Vec<String>,
    /// By their source.
    units: BTreeMap<String, TranslationUnit>,
}

/// What the names of sets, and which of them see each other, follow from.
struct About {
    family: String,
    /// The context of most of its sources, whose set has just the library's name.
    own: String,
    baseline: Vec<String>,
    /// The libraries whose modules it can import.
    visible: Vec<String>,
}

/// The sets of a build, or a part of them.
#[derive(Default)]
pub(super) struct Sets {
    sets: BTreeMap<Key, Content>,
    libraries: BTreeMap<String, About>,
}

/// The sets in the file at `path`. None, if there is no such file.
pub(super) fn read(path: &Path) -> Result<Vec<Set>> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        read => read.map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?,
    };
    let parse = || {
        let mut file: Value = serde_json::from_slice(&bytes).ok()?;
        (file["version"] == VERSION).then(|| serde_json::from_value(file["sets"].take()).ok())?
    };
    match parse() {
        Some(sets) => Ok(sets),
        None => fail!("{} is no build database that Robin can read; remove it", path.display()),
    }
}

pub(super) fn language(language: Language) -> &'static str {
    match language {
        Language::Cxx => "c++",
        Language::C => "c",
        Language::Asm => "ext:assembler",
        Language::PreprocessedAsm => "ext:assembler-with-cpp",
    }
}

/// The module that others can import from this node. A variant has the same modules as its original, and it is the
/// original's that everyone gets.
pub(super) fn provides<'n>(resolved: &Resolved, node: &'n Node) -> Option<&'n str> {
    let is_variant = resolved.libraries.iter().any(|l| l.name == node.library && l.variant_of.is_some());
    node.scan.as_ref()?.provides.as_deref().filter(|_| !is_variant)
}

/// Whether only the library of this node can import its module. That is so for a partition, unless there is a variant,
/// whose sources import the original's.
pub(super) fn is_private(resolved: &Resolved, node: &Node) -> bool {
    let is_partition = node.scan.iter().flat_map(|scan| &scan.provides).any(|module| module.contains(':'));
    is_partition && !resolved.libraries.iter().any(|l| l.variant_of.as_ref() == Some(&node.library))
}

fn short(context: Hash) -> String {
    context.to_string()[..8].into()
}

/// The arguments that a module needs to have in common with its importers, if those have the flags `context`.
fn baseline(plan: &Planned, context: &[String]) -> Vec<String> {
    let common = plan.common.all.iter().chain(&plan.common.cxx);
    let all = plan.toolchain.arguments(Language::Cxx, common.chain(context).cloned().collect());
    plan.toolchain.database_arguments(&all)
}

impl Sets {
    pub fn new(plan: &Planned) -> Sets {
        let resolved = &plan.resolved;
        let about = |context_flags: &[String], family: &str, visible| {
            let context = flags::context_flags(context_flags);
            let own = short(graph::context(plan.toolchain.id, &context));
            About { family: family.into(), own, baseline: baseline(plan, &context), visible }
        };
        let of_library = |library: &Library| {
            // One that is like most of them: C++, and without settings of its own.
            let unit = library.units.iter().min_by_key(|unit| (unit.language != Language::Cxx, unit.special))?;
            // A variant's modules are its original's.
            let has_modules =
                |name: &&String| resolved.libraries.iter().any(|l| l.name == **name && l.variant_of.is_none());
            let others = library.visible.iter().filter(|name| **name != library.name).filter(has_modules);
            let visible = others.cloned().chain([STD.to_string()]).collect();
            let family = library.variant_of.as_ref().unwrap_or(&library.name);
            Some((library.name.clone(), about(&unit.context_flags, family, visible)))
        };
        let std = (STD.to_string(), about(&resolved.std_flags, STD, vec![]));
        let libraries = std::iter::once(std).chain(resolved.libraries.iter().filter_map(of_library)).collect();
        Sets { sets: BTreeMap::new(), libraries }
    }

    pub fn add(&mut self, plan: &Planned, node: &Node, unit: TranslationUnit) {
        let set = self.sets.entry((node.library.clone(), short(node.context))).or_default();
        if set.units.is_empty() {
            set.baseline = baseline(plan, &flags::context_flags(&node.flags[..node.context_len]));
        }
        set.units.insert(unit.source.clone(), unit);
    }

    fn name(&self, (library, context): &Key) -> String {
        match self.libraries[library].own == *context {
            true => library.clone(),
            false => format!("{library}@{context}"),
        }
    }

    /// Which set of this build `set` is, which an earlier run wrote. None if it is of something else.
    fn key(&self, set: &Set) -> Option<Key> {
        let name = set.name.as_deref()?;
        if let Some(about) = self.libraries.get(name) {
            // Another build has other flags under this name.
            return (about.baseline == set.baseline_arguments).then(|| (name.into(), about.own.clone()));
        }
        let (library, context) = name.rsplit_once('@')?;
        self.libraries.contains_key(library).then(|| (library.into(), context.into()))
    }

    /// The file's text, with those units of `old` that are not replaced: by a unit here, or since their source
    /// `is_named`.
    pub fn merged(mut self, old: Vec<Set>, is_named: impl Fn(&str) -> bool) -> Result<Vec<u8>> {
        for set in old {
            let Some(key) = self.key(&set) else { continue };
            let content = self.sets.entry(key).or_default();
            if content.units.is_empty() {
                content.baseline = set.baseline_arguments;
            }
            for unit in set.translation_units.into_iter().filter(|unit| !is_named(&unit.source)) {
                content.units.entry(unit.source.clone()).or_insert(unit);
            }
        }
        self.sets.retain(|_, content| !content.units.is_empty());

        let mut order: Vec<(bool, String, Key)> = Vec::new();
        for (key, content) in &self.sets {
            // A reader may take the first unit of a source, which should be the one of its own library.
            let ending = format!(".{}.o", key.1);
            let is_for_others = content.units.values().all(|unit| unit.object.ends_with(&ending));
            order.push((is_for_others, self.name(key), key.clone()));
        }
        order.sort();
        let present: BTreeSet<Key> = self.sets.keys().cloned().collect();
        let mut sets = Vec::new();
        for (_, name, key) in order {
            let content = self.sets.remove(&key).unwrap_or_default();
            let about = &self.libraries[&key.0];
            let seen = about.visible.iter().map(|library| (library.clone(), key.1.clone()));
            sets.push(Set {
                name: Some(name),
                family_name: about.family.clone(),
                visible_sets: seen.filter(|key| present.contains(key)).map(|key| self.name(&key)).collect(),
                baseline_arguments: content.baseline,
                translation_units: content.units.into_values().collect(),
            });
        }
        let file = File { version: VERSION, revision: 0, sets };
        serde_json::to_vec_pretty(&file).map_err(|e| Error(e.to_string()))
    }
}
