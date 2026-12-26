//! What a build database says: which sources make up each target, and which modules each of them can import. The format
//! is that of P2977R2, https://www.open-std.org/jtc1/sc22/wg21/docs/papers/2024/p2977r2.html.
//!
//! A set is a library with one set of flags that its BMIs share with their importers. Whoever imports a module gets it
//! with their own flags, so a set sees those of other libraries that have the same flags as itself.
use super::*;
use crate::resolve::Library;
use serde_json::Value;

const VERSION: u32 = 1;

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
    /// By their source's path from the workspace.
    units: BTreeMap<String, TranslationUnit>,
    /// Whether this run found any of them.
    is_new: bool,
}

/// What the names of sets, and which of them see each other, follow from.
struct About {
    family: String,
    /// The context of most of its sources, whose set has just the library's name. None if a command says what it is,
    /// and this run had no need of it.
    own: Option<String>,
    /// The libraries whose modules it can import.
    visible: Vec<String>,
    /// Its sources, if they are all known.
    sources: Option<HashSet<String>>,
}

/// The sets of a build, or a part of them.
pub(super) struct Sets {
    root: PathBuf,
    toolchain: Hash,
    /// What comes before and after the context's flags in the arguments of a set.
    around: (Vec<String>, Vec<String>),
    /// What stands for the library of the standard library's modules. Some workspace may have one of that name.
    std: String,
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

/// The path of a unit's source from its folder.
fn subject(unit: &TranslationUnit) -> String {
    let inside = Path::new(&unit.source).strip_prefix(&unit.work_directory);
    inside.map_or(unit.source.clone(), |path| path.display().to_string().replace('\\', "/"))
}

impl Sets {
    /// `all` has every library of the build, of which `plan` may lack some that this run had no need of.
    pub fn new(plan: &Planned, all: &Resolved, root: &Path) -> Sets {
        let common = plan.common.all.iter().chain(&plan.common.cxx).cloned();
        let marker = String::new();
        let around = plan.toolchain.arguments(Language::Cxx, common.chain([marker.clone()]).collect());
        let around = plan.toolchain.database_arguments(&around);
        let at = around.iter().position(|argument| *argument == marker).expect("it is among them");
        let around = (around[..at].to_vec(), around[at + 1..].to_vec());

        let own = |flags: &[String]| Some(short(graph::context(plan.toolchain.id, &flags::context_flags(flags))));
        let is_open = |text: &String| all.commands.keys().any(|command| text.contains(&format!("{{{command}}}")));
        let std = if all.libraries.iter().any(|l| l.name == "std") { "(std)" } else { "std" }.to_string();
        let about = |library: &Library| {
            let library = plan.resolved.libraries.iter().find(|l| l.name == library.name).unwrap_or(library);
            // One that is like most of them: C++, and without settings of its own.
            let unit = library.units.iter().min_by_key(|unit| (unit.language != Language::Cxx, unit.special))?;
            // A variant's modules are its original's.
            let has_modules = |name: &&String| all.libraries.iter().any(|l| l.name == **name && l.variant_of.is_none());
            let others = library.visible.iter().filter(|name| **name != library.name).filter(has_modules);
            let sources = library.units.iter().map(|unit| &unit.source);
            let about = About {
                family: library.variant_of.as_ref().unwrap_or(&library.name).clone(),
                own: if unit.context_flags.iter().any(is_open) { None } else { own(&unit.context_flags) },
                visible: others.cloned().chain([std.clone()]).collect(),
                sources: (!sources.clone().any(is_open)).then(|| sources.cloned().collect()),
            };
            Some((library.name.clone(), about))
        };
        let mut libraries: BTreeMap<String, About> = all.libraries.iter().filter_map(about).collect();
        let own = own(&plan.resolved.std_flags);
        libraries.insert(std.clone(), About { family: std.clone(), own, visible: vec![], sources: None });
        Sets { root: root.into(), toolchain: plan.toolchain.id, around, std, sets: BTreeMap::new(), libraries }
    }

    pub fn add(&mut self, node: &Node, unit: TranslationUnit) {
        let sources = self.libraries.get(&node.library).and_then(|about| about.sources.as_ref());
        // A library of the workspace may have the same name as the one for `import std`.
        let is_std = node.library == "std" && !sources.is_some_and(|sources| sources.contains(&node.subject));
        let library = if is_std { &self.std } else { &node.library };
        let set = self.sets.entry((library.clone(), short(node.context))).or_default();
        if set.units.is_empty() {
            let context = flags::context_flags(&node.flags[..node.context_len]);
            set.baseline = [&self.around.0[..], &context, &self.around.1].concat();
        }
        set.is_new = true;
        set.units.insert(node.subject.clone(), unit);
    }

    fn name(&self, (library, context): &Key) -> String {
        match self.libraries[library].own.as_ref() == Some(context) {
            true => library.clone(),
            false => format!("{library}@{context}"),
        }
    }

    /// Takes over what an earlier run wrote and still holds, except for units whose source `is_named`.
    fn keep(&mut self, old: Vec<Set>, is_named: impl Fn(&str) -> bool) {
        let mut kept: Vec<(Key, Set)> = Vec::new();
        for set in old {
            let Some(name) = set.name.as_deref() else { continue };
            let (library, in_name) = match name.rsplit_once('@') {
                Some((library, context)) => (library, Some(context)),
                None => (name, None),
            };
            let Some(about) = self.libraries.get_mut(library) else { continue };
            let inner = set.baseline_arguments.strip_prefix(&self.around.0[..]);
            let context = inner.and_then(|rest| rest.strip_suffix(&self.around.1[..]));
            let context = context.map(|flags| short(graph::context(self.toolchain, flags)));
            let context = match (context, in_name) {
                (Some(context), None) => context,
                (Some(context), Some(named)) if context == named => context,
                // It is of another toolchain, and then the others are too.
                _ => return,
            };
            if in_name.is_none() && *about.own.get_or_insert(context.clone()) != context {
                // Another build has other flags under this name.
                continue;
            }
            kept.push(((library.into(), context), set));
        }

        // No other source has these modules any more.
        let mut providers: BTreeMap<String, (String, String)> = BTreeMap::new();
        for ((library, _), content) in &self.sets {
            for (subject, unit) in &content.units {
                providers.extend(unit.provides.keys().map(|m| (m.clone(), (library.clone(), subject.clone()))));
            }
        }
        let root = compdb::real(&self.root);
        let is_here = |folder: &str| Path::new(folder) == self.root || compdb::real(Path::new(folder)) == root;
        for ((library, context), set) in kept {
            let sources = self.libraries[&library].sources.as_ref();
            let content = self.sets.entry((library.clone(), context)).or_default();
            if content.units.is_empty() {
                content.baseline = set.baseline_arguments;
            }
            for unit in set.translation_units {
                let subject = subject(&unit);
                let is_source = sources.is_none_or(|sources| sources.contains(&subject));
                let own = (library.clone(), subject);
                let has_moved = unit.provides.keys().any(|m| providers.get(m).is_some_and(|provider| *provider != own));
                if is_here(&unit.work_directory) && is_source && !has_moved && !is_named(&unit.source) {
                    content.units.entry(own.1).or_insert(unit);
                }
            }
        }
        self.sets.retain(|_, content| !content.units.is_empty());
        self.drop_unseen();
    }

    /// Those that `key` sees.
    fn seen(&self, (library, context): &Key) -> Vec<Key> {
        let visible = self.libraries[library].visible.iter().map(|library| (library.clone(), context.clone()));
        visible.filter(|key| self.sets.contains_key(key)).collect()
    }

    /// Whether all that is in a set is there for other libraries. The names of its outputs say so.
    fn is_for_others(&self, key: &Key) -> bool {
        let ending = format!(".{}.o", key.1);
        self.sets[key].units.values().all(|unit| unit.object.ends_with(&ending))
    }

    /// Drops the sets that were for libraries which now have other flags.
    fn drop_unseen(&mut self) {
        let is_wanted = |key: &&Key| self.sets[key].is_new || !self.is_for_others(key);
        let mut pending: Vec<Key> = self.sets.keys().filter(is_wanted).cloned().collect();
        let mut wanted = BTreeSet::new();
        while let Some(key) = pending.pop() {
            if !wanted.contains(&key) {
                pending.extend(self.seen(&key));
                wanted.insert(key);
            }
        }
        self.sets.retain(|key, _| wanted.contains(key));
    }

    /// The file's text, with what holds of the `old` sets.
    pub fn merged(mut self, old: Vec<Set>, is_named: impl Fn(&str) -> bool) -> Result<Vec<u8>> {
        self.keep(old, is_named);
        // A reader may take the first unit of a source, which should be the one of its own library.
        let heads = self.sets.keys().map(|key| {
            let visible: Vec<String> = self.seen(key).iter().map(|key| self.name(key)).collect();
            (self.is_for_others(key), self.name(key), self.libraries[&key.0].family.clone(), visible)
        });
        let heads: Vec<_> = heads.collect();
        let mut sets: Vec<_> = heads.into_iter().zip(self.sets.into_values()).collect();
        sets.sort_by(|((a_others, a, ..), _), ((b_others, b, ..), _)| (a_others, a).cmp(&(b_others, b)));
        let set =
            |((_, name, family_name, visible_sets), content): ((bool, String, String, Vec<String>), Content)| Set {
                name: Some(name),
                family_name,
                visible_sets,
                baseline_arguments: content.baseline,
                translation_units: content.units.into_values().collect(),
            };
        let file = File { version: VERSION, revision: 0, sets: sets.into_iter().map(set).collect() };
        serde_json::to_vec_pretty(&file).map_err(|e| Error(e.to_string()))
    }
}
