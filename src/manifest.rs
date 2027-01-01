//! `robin.toml`: its types, and loading every one in a workspace.
use crate::resolve::Language;
use crate::rules::{Call, Rule, Rules, Type};
use crate::{Error, Result, fail, files, layout};
use globset::GlobBuilder;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

mod folder;
mod option;
mod target;
pub use folder::Folder;
pub use option::{Choice, Value};
pub use target::{Declared, FileSettings, Found, Intent, Kind, Library, Public, Settings, When};

type Map<T> = BTreeMap<String, T>;

pub struct Workspace {
    pub root: PathBuf,
    pub toolchains: Map<Toolchain>,
    pub platforms: Map<Platform>,
    pub profiles: Map<Profile>,
    pub presets: Map<Settings>,
    pub options: Map<Choice>,
    pub builds: Map<Build>,
    pub tools: Map<Tool>,
    /// The names of the dependencies it can fetch.
    pub fetches: BTreeSet<String>,
    pub tests: Map<Test>,
    pub products: Map<Product>,
    pub commands: Map<Command>,
    pub libraries: Map<Library>,
    /// Whether all of it was loaded, rather than what some targets need.
    pub whole: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Toolchain {
    pub root: Folder,
    /// `compiler` as it is written, and what that means. It is read after the file, to name the toolchain if it is wrong.
    #[serde(rename = "compiler")]
    program: Option<String>,
    #[serde(skip)]
    pub compiler: CompilerName,
    #[serde(default)]
    pub links: Map<Folder>,
    pub sysroot: Option<String>,
    #[serde(default)]
    pub flags: Vec<String>,
    pub std: Option<Std>,
}

/// The compiler of a toolchain, as its program's name in `bin` tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CompilerName {
    #[default]
    Clang,
    Gcc {
        program: String,
    },
}

impl CompilerName {
    pub fn new(program: &str) -> Result<CompilerName> {
        if program.is_empty() || program.contains(['/', '\\']) {
            fail!("`compiler` is the name of a program in `bin`, without a folder, not `{program}`");
        }
        if program == "clang++" {
            Ok(CompilerName::Clang)
        } else if program.contains("clang") {
            fail!("`compiler` cannot be `{program}`: Clang is `clang++`, and which one is chosen by its `root`");
        } else if program.contains("g++") {
            Ok(CompilerName::Gcc { program: program.into() })
        } else {
            fail!("`compiler` is `clang++` or a GCC with `g++` in its name, not `{program}`");
        }
    }

    /// The compiler itself.
    pub fn program(&self) -> &str {
        match self {
            CompilerName::Clang => "clang++",
            CompilerName::Gcc { program } => program,
        }
    }

    /// The archiver beside it. GCC's has the same prefix and suffix as the compiler.
    pub fn archiver(&self) -> String {
        match self {
            CompilerName::Clang => "llvm-ar".into(),
            CompilerName::Gcc { program } => {
                let (before, after) = program.rsplit_once("g++").expect("GCC has `g++` in its name");
                format!("{before}gcc-ar{after}")
            }
        }
    }
}

/// Where `import std` comes from.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Std {
    /// A `*.modules.json`, or `auto` to ask the compiler for the library's own.
    pub manifest: Option<String>,
    /// A command target whose outputs include `std.cppm` and `std.compat.cppm`.
    pub command: Option<String>,
    /// A header included before every C++ source.
    pub include_first: Option<String>,
    #[serde(default)]
    pub module_unit_defines: Vec<String>,
    /// Searched as system folders by every C++ compile.
    #[serde(default)]
    pub include_dirs: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub toolchain: String,
    /// Presets whose flags come before its own.
    #[serde(default, rename = "use")]
    pub use_: Vec<String>,
    #[serde(default)]
    pub flags: Vec<String>,
    /// Flags that only C++ sources get.
    #[serde(default)]
    pub cxx_flags: Vec<String>,
    /// Flags that only C sources get.
    #[serde(default)]
    pub c_flags: Vec<String>,
    #[serde(default)]
    pub defines: Vec<String>,
    #[serde(default)]
    pub link_flags: Vec<String>,
    /// What tests run their programs with, if this computer cannot: a program and its first arguments.
    #[serde(default)]
    pub emulator: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Presets whose flags come before its own.
    #[serde(default, rename = "use")]
    pub use_: Vec<String>,
    #[serde(default)]
    pub flags: Vec<String>,
    /// Flags that only C++ sources get.
    #[serde(default)]
    pub cxx_flags: Vec<String>,
    /// Flags that only C sources get.
    #[serde(default)]
    pub c_flags: Vec<String>,
    #[serde(default)]
    pub defines: Vec<String>,
    #[serde(default)]
    pub link_flags: Vec<String>,
    /// What each intent means in this profile. One that says nothing of any does not optimise.
    pub speed: Option<Vec<String>>,
    pub size: Option<Vec<String>>,
    pub debug: Option<Vec<String>>,
    pub lto: Option<Lto>,
    /// Clang's names of the sanitizers that check the workspace's own code.
    #[serde(default)]
    pub sanitize: Vec<String>,
    /// A file that says what they leave out, in Clang's format.
    pub sanitize_ignore: Option<String>,
    /// Whether they check fetched code and `std` as well.
    #[serde(default)]
    pub sanitize_all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lto {
    Thin,
    Full,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub platform: String,
    pub profile: String,
    #[serde(default)]
    pub options: Map<Value>,
    /// The systems that it is meant for, by Rust's names of them. Empty for all.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// The systems that Robin runs on.
const HOSTS: [&str; 3] = ["linux", "macos", "windows"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// Names to look for on PATH, in order.
    pub find: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub run: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub depfile: Option<String>,
}

/// Code from elsewhere, pinned by its contents.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fetch {
    /// A repository, and which commit of it.
    pub git: Option<String>,
    pub commit: Option<String>,
    /// Whether to get the repository's submodules too.
    #[serde(default)]
    pub submodules: bool,
    /// An archive, and its hash.
    pub url: Option<String>,
    pub sha256: Option<String>,
    /// A file in the workspace that stands for the robin.toml it does not have.
    pub manifest: Option<String>,
}

/// A run of an executable that shows whether something works.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Test {
    /// The executable or tool to run.
    pub run: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Map<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    /// The platforms, profiles and builds that have it, of those that have its program. Empty for all.
    #[serde(default)]
    pub only: Vec<String>,
    /// How many seconds it may take.
    #[serde(default = "five_minutes")]
    pub timeout: u64,
    /// The file for what it prints, in the build's folder of outputs.
    pub output: Option<String>,
    /// The robin.toml it came from, for messages.
    #[serde(skip)]
    pub file: String,
}

/// What a command makes from programs and link lists.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Product {
    /// The program and its arguments.
    pub run: Vec<String>,
    #[serde(default)]
    pub env: Map<String>,
    /// The files that it makes, in the build's folder of outputs.
    pub outputs: Vec<String>,
    /// The platforms, profiles and builds that have it, of those that have all it needs. Empty for all.
    #[serde(default)]
    pub only: Vec<String>,
    /// The robin.toml it came from, for messages.
    #[serde(skip)]
    pub file: String,
}

impl Product {
    /// The names that stand in its braces.
    pub fn names(&self) -> BTreeSet<String> {
        self.run.iter().chain(self.env.values()).flat_map(|text| crate::resolve::names(text)).collect()
    }

    /// The executables, plugins and link lists that it names.
    pub fn needs(&self, ws: &Workspace) -> BTreeSet<String> {
        let is_linked = |name: &String| ws.libraries.get(name).is_some_and(|l| l.kind.is_linked());
        self.names().into_iter().filter(is_linked).collect()
    }

    /// Fails if something in braces is nothing that it can have.
    pub fn check_names(&self, name: &str, ws: &Workspace) -> Result<()> {
        let needs = self.needs(ws);
        let is_known = |name: &String| {
            [OUT, JOBS].contains(&name.as_str())
                || needs.contains(name)
                || ws.tools.contains_key(name)
                || ws.is_known_early(name)
        };
        match self.names().iter().find(|name| !is_known(name)) {
            Some(other) => {
                let is_there = BUILT_IN.contains(&other.as_str())
                    || ws.commands.contains_key(other)
                    || ws.products.contains_key(other)
                    || ws.libraries.contains_key(other);
                if is_there {
                    fail!("{}: product `{name}`: products cannot have `{{{other}}}`", self.file);
                }
                fail!("{}: product `{name}`: there is nothing called `{other}`", self.file)
            }
            None => Ok(()),
        }
    }

    fn finished(self, file: &str) -> Result<Product> {
        if self.run.is_empty() {
            fail!("it needs a program in `run`");
        }
        if self.outputs.is_empty() {
            fail!("it needs `outputs`");
        }
        let outputs = self.outputs.iter().map(|path| output(path)).collect::<Result<Vec<_>>>()?;
        let mut seen = BTreeSet::new();
        if let Some(twice) = outputs.iter().find(|path| !seen.insert(*path)) {
            fail!("`{twice}` is twice in `outputs`");
        }
        Ok(Product { file: file.into(), outputs, ..self })
    }
}

/// The path of a test's or product's output, written in one way only.
fn output(path: &str) -> Result<String> {
    use std::path::Component;
    let mut parts = Vec::new();
    for part in Path::new(&path.replace('\\', "/")).components() {
        match part {
            Component::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => fail!("`{path}` leaves the folder of outputs"),
        }
    }
    if parts.is_empty() {
        fail!("`{path}` names no file");
    }
    Ok(parts.join("/"))
}

fn five_minutes() -> u64 {
    300
}

/// What only the robin.toml in the workspace's root can have.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Top {
    /// The oldest Robin that understands the workspace. It is checked before anything else.
    #[serde(rename = "min_robin")]
    _min_robin: Option<toml::Value>,
    toolchain: Map<Toolchain>,
    platform: Map<Platform>,
    profile: Map<Profile>,
    preset: Map<Settings>,
    option: Map<Choice>,
    build: Map<Build>,
    tool: Map<Tool>,
    fetch: Map<Fetch>,
    /// The files that define rules.
    rules: Vec<String>,
}

/// What every robin.toml can have.
#[derive(Default)]
struct Targets {
    commands: Map<Command>,
    tests: Map<Test>,
    products: Map<Product>,
    all: Vec<(Kind, String, Settings)>,
}

const NAME: &str = "robin.toml";

/// Loads the workspace at `root`, without any dependencies it would fetch.
pub fn load(root: &Path) -> Result<Workspace> {
    load_with(root, None, None, &mut |name, _| fail!("`{name}` has not been fetched"))
}

/// Loads the workspace at `root`. `fetch` is called for each dependency that `wanted`, or all of the workspace's own
/// targets, may use in any build, and has to put its files in place. `instead` is a robin.toml and the text to take for
/// it.
pub fn load_with(
    root: &Path,
    wanted: Option<&BTreeSet<String>>,
    instead: Option<(&str, &str)>,
    fetch: &mut dyn FnMut(&str, &Fetch) -> Result<()>,
) -> Result<Workspace> {
    let root = open(root)?;
    let read = |root: &Path, file: &str| match instead {
        Some((other, text)) if other == file => Ok(text.to_string()),
        _ => read(root, file),
    };
    let mut trees = vec![Tree::new(&root, files::walk(&root)?)];
    let mut top = Top::default();
    let mut manifests = Vec::new();
    let mut instances = Vec::new();
    for dir in &trees[0].manifests {
        let file = under(dir, NAME);
        let text = read(&root, &file)?;
        let Parsed { top: own, targets, instances: made_by_rules } = parse(&file, &text, dir.is_empty())?;
        if dir.is_empty() {
            top = own;
            for (name, toolchain) in &mut top.toolchain {
                if let Some(program) = &toolchain.program {
                    let compiler = CompilerName::new(program);
                    toolchain.compiler = compiler.map_err(|e| Error(format!("{file}: toolchain `{name}`: {e}")))?;
                }
            }
        }
        instances.extend(made_by_rules.into_iter().map(|i| (dir.clone(), file.clone(), i)));
        manifests.push(Manifest {
            dir: dir.clone(),
            file,
            text: Some(text),
            targets,
            tree: 0,
            from: None,
            declared: None,
        });
    }
    // Without rule files there is no need to start the interpreter.
    let mut rules = if top.rules.is_empty() { None } else { Some(Rules::load(&root, &top.rules)?) };
    for (dir, file, instance) in instances {
        let known = rules.as_mut().and_then(|r| Some((r.all.get(&instance.kind)?.clone(), r)));
        let Some((rule, rules)) = known else {
            fail!("{}", no_rule(&file, &instance));
        };
        manifests.push(top.made(&root, &trees[0], (&dir, &file), instance, rules, &rule)?);
    }
    // The manifests that say what is in a dependency can be read before it is there.
    let mut described = BTreeMap::new();
    for (name, spec) in &top.fetch {
        spec.check().map_err(|e| Error(format!("{NAME}: fetch `{name}`: {e}")))?;
        if let Some(file) = &spec.manifest {
            let text = read(&root, file)?;
            let targets = parse_other(file, &text, false)?;
            let dir = layout::fetch(name);
            described.insert(
                name.clone(),
                Manifest {
                    dir,
                    file: file.clone(),
                    text: Some(text),
                    targets,
                    tree: 0,
                    from: Some(name.clone()),
                    declared: None,
                },
            );
        }
    }
    let mut fetched = BTreeSet::new();
    loop {
        let used = top.used(&root, &manifests, &described, wanted);
        let Some(name) = used.into_iter().find(|name| !fetched.contains(name)) else { break };
        fetch(&name, &top.fetch[&name])?;
        let dir = layout::fetch(&name);
        let files = files::walk(&root.join(&dir))?.into_iter().map(|f| format!("{dir}/{f}")).collect();
        let mut tree = Tree::new(&root, files);
        let number = trees.len();
        if let Some(manifest) = described.remove(&name) {
            tree.manifests = BTreeSet::from([dir]);
            manifests.push(Manifest { tree: number, ..manifest });
        } else {
            for dir in &tree.manifests {
                let file = under(dir, NAME);
                let text = read(&root, &file)?;
                // Of the settings in its root only the targets are of use here.
                let targets = parse_other(&file, &text, *dir == layout::fetch(&name))?;
                let from = Some(name.clone());
                manifests.push(Manifest {
                    dir: dir.clone(),
                    file,
                    text: Some(text),
                    targets,
                    tree: number,
                    from,
                    declared: None,
                });
            }
        }
        trees.push(tree);
        fetched.insert(name);
    }

    let mut owners: Map<String> = BTreeMap::new();
    let mut texts: Map<String> = BTreeMap::new();
    let mut libraries = BTreeMap::new();
    let mut commands = BTreeMap::new();
    let mut tests: Map<Test> = BTreeMap::new();
    let mut products: Map<Product> = BTreeMap::new();
    for manifest in manifests {
        let Manifest { dir, file, text, targets, tree, from, declared } = manifest;
        let own_products = targets.products.into_iter().filter(|_| from.is_none());
        let own_products: Vec<_> = own_products.collect();
        let names = targets.commands.keys().chain(targets.all.iter().map(|(_, name, _)| name));
        for name in names.chain(own_products.iter().map(|(name, _)| name)) {
            if let Some(other) = owners.insert(name.clone(), file.clone()) {
                fail!("target `{name}` is declared in both {other} and {file}");
            }
        }
        for (name, mut command) in targets.commands {
            let at = |e: Error| Error(format!("{file}: command `{name}`: {e}"));
            command.inputs = trees[tree].expand(&dir, &command.inputs).map_err(at)?;
            commands.insert(name, command);
        }
        for (kind, name, settings) in targets.all {
            let own = || Declared { file: file.clone(), kind: kind.key().into(), name: name.clone(), deps: vec![] };
            let declared = declared.clone().unwrap_or_else(own);
            let (dir, file) = (dir.clone(), file.clone());
            let library = Library { kind, declared, dir, file, fetched: from.is_some(), settings };
            libraries.insert(name, (library, tree));
        }
        for (name, product) in own_products {
            let product = product.finished(&file).map_err(|e| Error(format!("{file}: product `{name}`: {e}")))?;
            products.insert(name, product);
        }
        // A dependency's own tests are not ours to run.
        for (name, test) in targets.tests.into_iter().filter(|_| from.is_none()) {
            let output = test.output.as_ref().map(|path| output(path)).transpose();
            let output = output.map_err(|e| Error(format!("{file}: test `{name}`: {e}")))?;
            if let Some(other) = tests.insert(name.clone(), Test { file: file.clone(), output, ..test }) {
                fail!("test `{name}` is declared in both {} and {file}", other.file);
            }
        }
        texts.extend(text.map(|text| (file, text)));
    }
    // Nothing wanted needs what was not fetched, but other targets still name it.
    let absent = || {
        (
            Library {
                kind: Kind::Library,
                declared: Declared::default(),
                dir: String::new(),
                file: NAME.into(),
                fetched: true,
                settings: Settings::default(),
            },
            0,
        )
    };
    let unseen = top.fetch.iter().any(|(name, spec)| spec.manifest.is_none() && !fetched.contains(name));
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for manifest in described.into_values() {
        let all = manifest.targets.all.into_iter();
        missing.extend(all.filter(|(kind, ..)| !kind.is_linked()).map(|(_, name, _)| name));
        commands.extend(manifest.targets.commands);
    }
    if unseen {
        let mut named = Mentions::default();
        libraries.values().for_each(|(library, _)| named.settings(&library.settings));
        missing.extend(named.deps.into_iter().map(String::from));
    }
    for name in missing {
        libraries.entry(name).or_insert_with(absent);
    }
    let mut ws = Workspace {
        root,
        whole: wanted.is_none(),
        toolchains: top.toolchain,
        platforms: top.platform,
        profiles: top.profile,
        presets: BTreeMap::new(),
        options: top.option,
        builds: top.build,
        tools: top.tool,
        fetches: top.fetch.into_keys().collect(),
        tests,
        products,
        commands,
        libraries: BTreeMap::new(),
    };
    ws.check_names()?;
    for (name, build) in &ws.builds {
        if let Some(host) = build.hosts.iter().find(|host| !HOSTS.contains(&host.as_str())) {
            fail!("{NAME}: build `{name}`: there is no system `{host}` (there is {})", HOSTS.join(", "));
        }
    }
    for (name, mut settings) in top.preset {
        let place = Place { file: NAME, dir: "", what: format!("preset `{name}`"), text: texts.get(NAME) };
        ws.finish(&trees[0], &place, &mut settings)?;
        settings.check_preset().map_err(|e| place.error(e))?;
        ws.presets.insert(name, settings);
    }
    for (name, (mut library, tree)) in libraries {
        let place = Place {
            file: &library.file,
            dir: &library.dir,
            what: format!("{} `{name}`", library.kind),
            text: texts.get(&library.file),
        };
        // Before its paths are looked for, too.
        library.settings.check_target(library.kind).map_err(|e| place.error(e))?;
        ws.finish(&trees[tree], &place, &mut library.settings)?;
        library.settings.check_target(library.kind).map_err(|e| place.error(e))?;
        let settings = &mut library.settings;
        if settings.variant_of.is_some() {
            // Its sources import its own modules, which then have to be built with them too.
            let as_flags = |block: &mut Settings| {
                block.flags.extend(std::mem::take(&mut block.defines).iter().map(|d| format!("-D{d}")));
            };
            as_flags(settings);
            settings.when.iter_mut().for_each(|(_, block)| as_flags(block));
        }
        ws.libraries.insert(name, library);
    }
    ws.check_references()?;
    if let Some(rules) = &rules {
        ws.check_claims(rules, &trees[0].files)?;
    }
    Ok(ws)
}

/// The builds and options of the workspace at `root`, going by its first robin.toml alone.
pub fn choices(root: &Path) -> Result<(Map<Build>, Map<Choice>)> {
    let top = parse(NAME, &read(root, NAME)?, true)?.top;
    Ok((top.build, top.option))
}

fn no_rule(file: &str, instance: &Instance) -> String {
    let Instance { kind, line, .. } = instance;
    format!("{file}:{line}: there is no rule `{kind}`, nor anything else of that name")
}

/// The targets in a dependency's manifest, which has no rules to use.
fn parse_other(file: &str, text: &str, is_top: bool) -> Result<Targets> {
    let parsed = parse(file, text, is_top)?;
    match parsed.instances.first() {
        Some(instance) => fail!("{}", no_rule(file, instance)),
        None => Ok(parsed.targets),
    }
}

/// The real path of the workspace at `root`.
pub fn open(root: &Path) -> Result<PathBuf> {
    let root = match std::fs::canonicalize(root) {
        Ok(root) => files::plain(root),
        Err(e) => fail!("cannot open {}: {e}", root.display()),
    };
    if !root.join(NAME).is_file() {
        fail!("no {NAME} in {}", root.display());
    }
    Ok(root)
}

/// The workspace that the folder `dir` seems to be a part of, if it is not one itself.
pub fn around(dir: &Path) -> Option<PathBuf> {
    let has_toolchain = |dir: &Path| {
        let text = std::fs::read_to_string(dir.join(NAME)).unwrap_or_default();
        text.parse::<toml::Table>().is_ok_and(|table| table.contains_key("toolchain"))
    };
    let dir = files::plain(std::fs::canonicalize(dir).ok()?);
    if has_toolchain(&dir) {
        return None;
    }
    dir.ancestors().skip(1).find(|dir| has_toolchain(dir)).map(PathBuf::from)
}

fn read(root: &Path, file: &str) -> Result<String> {
    std::fs::read_to_string(root.join(file)).map_err(|e| Error(format!("{file}: {e}")))
}

/// One robin.toml, or a file that stands for a dependency's.
struct Manifest {
    dir: String,
    file: String,
    /// None if a rule made it, so that no file has its lines.
    text: Option<String>,
    targets: Targets,
    /// Which of the trees its patterns search.
    tree: usize,
    /// The dependency it describes.
    from: Option<String>,
    /// The table that a rule made it from.
    declared: Option<Declared>,
}

/// What is written in a target: the libraries it lists, and all other text, where placeholders may be.
#[derive(Default)]
struct Mentions<'a> {
    deps: Vec<&'a str>,
    texts: Vec<&'a str>,
    /// Files with lists of sources, relative to the robin.toml.
    lists: Vec<&'a str>,
    presets: Vec<&'a str>,
}

impl<'a> Mentions<'a> {
    fn settings(&mut self, s: &'a Settings) {
        self.presets.extend(s.use_.iter().map(|t| t.as_str()));
        for deps in [&s.deps, &s.private_deps, &s.compile_deps, &s.link_deps, &s.link_whole] {
            self.deps.extend(deps.iter().map(|t| t.as_str()));
        }
        self.deps.extend(s.variant_of.as_deref());
        let folders = [&s.include_dirs, &s.system_include_dirs, &s.public.include_dirs, &s.public.system_include_dirs];
        let flags = [
            &s.sources,
            &s.exclude,
            &s.features,
            &s.flags,
            &s.cxx_flags,
            &s.c_flags,
            &s.defines,
            &s.public.defines,
            &s.link_flags,
        ];
        for texts in folders.into_iter().chain(flags) {
            self.texts.extend(texts.iter().map(|t| t.as_str()));
        }
        self.lists.extend(s.sources.iter().chain(&s.exclude).filter_map(|t| t.strip_prefix('@')));
        for file in s.files.values() {
            self.texts.extend(file.flags.iter().chain(&file.defines).map(|t| t.as_str()));
        }
        // Not typed yet, so any text may be a library's name. One too many does little harm.
        s.raw_when.values().for_each(|block| block.get_ref().values().for_each(|value| self.any(value)));
    }

    fn any(&mut self, value: &'a toml::Value) {
        match value {
            toml::Value::String(text) => {
                self.deps.push(text);
                self.texts.push(text);
                self.lists.extend(text.strip_prefix('@'));
            }
            toml::Value::Array(values) => values.iter().for_each(|v| self.any(v)),
            toml::Value::Table(table) => table.values().for_each(|v| self.any(v)),
            _ => {}
        }
    }
}

impl Top {
    /// Whether `{name}` in a product is anything but a program or a link list.
    fn has_early(&self, name: &str) -> bool {
        let mut links = self.toolchain.values().flat_map(|t| t.links.keys());
        [OUT, JOBS, "root"].contains(&name)
            || self.option.contains_key(name.strip_suffix(".index").unwrap_or(name))
            || self.tool.contains_key(name)
            || self.fetch.contains_key(name)
            || links.any(|link| link == name)
    }

    /// Has `rule` make its targets, which it writes as a robin.toml in the root would.
    fn made(
        &self,
        root: &Path,
        tree: &Tree,
        (dir, file): (&str, &str),
        instance: Instance,
        rules: &mut Rules,
        rule: &Rule,
    ) -> Result<Manifest> {
        let Instance { kind, name, line, attributes } = instance;
        let what = format!("{kind} `{name}`");
        let mut values = serde_json::Map::new();
        for (key, line, value) in attributes {
            let wrong = |e: Error| Error(format!("{file}:{line}: {what}: {e}"));
            let Some(attribute) = rule.attributes.get(&key) else {
                let all = rule.attributes.keys().cloned().collect::<Vec<_>>().join(", ");
                return Err(wrong(Error(format!("there is no attribute `{key}` (it has {all})"))));
            };
            values.insert(key.clone(), self.attribute(tree, dir, &key, attribute.kind, value).map_err(wrong)?);
        }
        for (key, attribute) in &rule.attributes {
            match &attribute.default {
                Some(default) if !values.contains_key(key) => drop(values.insert(key.clone(), default.clone())),
                None if !values.contains_key(key) => fail!("{file}:{line}: {what}: it needs `{key}`"),
                _ => {}
            }
        }
        let is_option = |key: &String| rule.attributes[key].kind == Type::Option;
        let options = values.keys().filter(|key| is_option(key)).cloned().collect();
        let at = |e: Error| Error(format!("{file}: {what}: {e}"));
        let deps = rule.attributes.get("deps").and_then(|deps| deps.default.as_ref()?.as_array());
        let deps = deps.into_iter().flatten().filter_map(|dep| Some(dep.as_str()?.to_string())).collect();
        let declared = Some(Declared { file: file.into(), kind: kind.clone(), name: name.clone(), deps });
        let call = Call { rule: kind, name, folder: dir.into(), attributes: values, options };
        let made = rules.call(&call).map_err(at)?;
        for (path, text) in made.files {
            let path = root.join(path);
            if !std::fs::read(&path).is_ok_and(|there| there == text.as_bytes()) {
                let aside = path.with_added_extension(std::process::id().to_string());
                files::write_whole(&path, text.as_bytes(), &aside).map_err(at)?;
            }
            layout::used(&path);
        }
        let text = toml::to_string(&made.targets).map_err(|e| at(Error(e.to_string())))?;
        let targets = parse_other("its targets", &text, false).map_err(at)?;
        // Its paths are from the root, whatever folder the robin.toml is in.
        let file = format!("{file} ({what})");
        Ok(Manifest { dir: String::new(), file, text: None, targets, tree: 0, from: None, declared })
    }

    /// An attribute's value as its rule gets it, with paths from the root.
    fn attribute(&self, tree: &Tree, dir: &str, key: &str, kind: Type, value: toml::Value) -> Result<Json> {
        let list = |value: toml::Value| -> Result<Vec<String>> {
            value.try_into().map_err(|_| Error(format!("`{key}` must be a list of strings")))
        };
        let text = |value: toml::Value| -> Result<String> {
            value.try_into().map_err(|_| Error(format!("`{key}` must be a string")))
        };
        Ok(match kind {
            Type::Text => text(value)?.into(),
            Type::List | Type::Targets => list(value)?.into(),
            Type::Folders => list(value)?.iter().map(|f| inside(dir, f)).collect::<Result<Vec<_>>>()?.into(),
            Type::Sources => tree.expand(dir, &list(value)?)?.into(),
            Type::Source => {
                let files = tree.expand(dir, &[text(value)?])?;
                match <[String; 1]>::try_from(files) {
                    Ok([file]) => file.into(),
                    Err(files) => fail!("`{key}` must be one file, not {}", files.len()),
                }
            }
            Type::Option => {
                let name = text(value)?;
                let Some(option) = self.option.get(&name) else { fail!("there is no option `{name}`") };
                serde_json::json!({ "name": name, "values": option.values(&name)? })
            }
        })
    }

    /// The dependencies that `wanted`, or all of the workspace's own targets, may use, as far as can be told from the
    /// manifests there are.
    fn used(
        &self,
        root: &Path,
        manifests: &[Manifest],
        described: &Map<Manifest>,
        wanted: Option<&BTreeSet<String>>,
    ) -> BTreeSet<String> {
        let mut targets: BTreeMap<&str, (&Manifest, &Settings)> = BTreeMap::new();
        let mut commands: BTreeMap<&str, (&Manifest, &Command)> = BTreeMap::new();
        let mut products: BTreeMap<&str, &Product> = BTreeMap::new();
        for manifest in manifests.iter().chain(described.values()) {
            let own = manifest.targets.all.iter();
            targets.extend(own.map(|(_, name, settings)| (name.as_str(), (manifest, settings))));
            commands.extend(manifest.targets.commands.iter().map(|(name, c)| (name.as_str(), (manifest, c))));
            if manifest.from.is_none() {
                products.extend(manifest.targets.products.iter().map(|(name, product)| (name.as_str(), product)));
            }
        }
        let mut now = Mentions::default();
        match wanted {
            Some(names) => {
                now.deps.extend(names.iter().map(|n| n.as_str()).filter(|name| !products.contains_key(name)))
            }
            None => now.deps.extend(targets.iter().filter(|(_, (m, _))| m.from.is_none()).map(|(name, _)| *name)),
        }
        // A product stands for what it names. That may be in a dependency that brings a manifest of its own.
        let is_wanted = |name: &str| wanted.is_none_or(|wanted| wanted.contains(name));
        let mut named = BTreeSet::new();
        for product in products.iter().filter(|(name, _)| is_wanted(name)).map(|(_, product)| product) {
            let texts = || product.run.iter().chain(product.env.values()).map(|t| t.as_str());
            now.texts.extend(texts());
            named.extend(product.names().into_iter().filter(|name| !self.has_early(name)));
        }
        now.deps.extend(named.iter().map(|name| name.as_str()));
        for platform in self.platform.values() {
            now.presets.extend(platform.use_.iter().map(|t| t.as_str()));
            let flags = [&platform.flags, &platform.cxx_flags, &platform.c_flags, &platform.defines];
            now.texts.extend(
                flags.into_iter().chain([&platform.link_flags, &platform.emulator]).flatten().map(|t| t.as_str()),
            );
        }
        for profile in self.profile.values() {
            now.presets.extend(profile.use_.iter().map(|t| t.as_str()));
            let flags = [&profile.flags, &profile.cxx_flags, &profile.c_flags, &profile.defines, &profile.link_flags];
            let more = [&profile.speed, &profile.size, &profile.debug].into_iter().flatten();
            now.texts.extend(flags.into_iter().chain(more).flatten().map(|t| t.as_str()));
        }
        let std_commands = self.toolchain.values().filter_map(|t| t.std.as_ref()?.command.as_deref());
        let mut names: Vec<&str> = std_commands.collect();

        let mut used = BTreeSet::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut unknown = false;
        // A list that cannot be read is complained of once its target is wanted.
        let listed = |now: &mut Mentions, dir: &str| -> Vec<&str> {
            let files = std::mem::take(&mut now.lists).into_iter().filter_map(|list| inside(dir, list).ok());
            let texts: String = files.filter_map(|file| std::fs::read_to_string(root.join(file)).ok()).collect();
            let known = |name: &str| {
                let fetched = self.fetch.get_key_value(name).map(|(name, _)| name.as_str());
                fetched.or_else(|| commands.get_key_value(name).map(|(name, _)| *name))
            };
            in_braces(&texts).filter_map(known).collect()
        };
        loop {
            if let Some(dep) = now.deps.pop() {
                if seen.insert(dep) {
                    match targets.get(dep) {
                        Some((manifest, settings)) => {
                            used.extend(manifest.from.clone());
                            now.settings(settings);
                            names.extend(listed(&mut now, &manifest.dir));
                        }
                        None => unknown = true,
                    }
                }
            } else if let Some(preset) = now.presets.pop() {
                if let Some(settings) = self.preset.get(preset).filter(|_| seen.insert(preset)) {
                    now.settings(settings);
                    names.extend(listed(&mut now, ""));
                }
            } else if let Some(text) = now.texts.pop() {
                names.extend(in_braces(text));
            } else if let Some(name) = names.pop() {
                if self.fetch.contains_key(name) {
                    used.insert(name.to_string());
                } else if let Some((manifest, command)) = commands.get(name).filter(|_| seen.insert(name)) {
                    used.extend(manifest.from.clone());
                    now.texts.extend(command.run.iter().chain(&command.inputs).map(|t| t.as_str()));
                }
            } else {
                break;
            }
        }
        if unknown {
            // It may be in one that brings a manifest of its own.
            used.extend(self.fetch.iter().filter(|(_, spec)| spec.manifest.is_none()).map(|(name, _)| name.clone()));
        }
        used
    }
}

impl Fetch {
    fn check(&self) -> Result<()> {
        let hex = |text: &str, lengths: &[usize]| {
            lengths.contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit())
        };
        match (&self.git, &self.commit, &self.url, &self.sha256) {
            (Some(_), Some(commit), None, None) if hex(commit, &[40, 64]) => Ok(()),
            (Some(_), Some(commit), None, None) => {
                fail!("`{commit}` is not a full commit ID; the names of branches and tags can move")
            }
            (None, None, Some(_), Some(_)) if self.submodules => fail!("an archive has no `submodules`"),
            (None, None, Some(_), Some(hash)) if hex(hash, &[64]) => Ok(()),
            (None, None, Some(_), Some(hash)) => fail!("`{hash}` is not a SHA-256 hash, which has 64 hex digits"),
            _ => fail!("it needs either `git` and `commit`, or `url` and `sha256`"),
        }
    }
}

/// What stands between braces in `text`.
fn in_braces(text: &str) -> impl Iterator<Item = &str> {
    text.split('{').skip(1).filter_map(|rest| Some(rest.split_once('}')?.0))
}

fn under(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn line(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1
}

/// The fields of `Top`.
const TOP: [&str; 10] =
    ["min_robin", "toolchain", "platform", "profile", "preset", "option", "build", "tool", "fetch", "rules"];

/// Placeholders the executor fills in: the compiler, a command's scratch output folder, and the flags every
/// compile starts with: the toolchain's, the platform's and the profile's.
pub const BUILT_IN: [&str; 4] = ["cxx", "clang", "out", "flags"];

/// The folder that a command or a product writes to, and how many jobs a product may run at once.
pub const OUT: &str = "out";
pub const JOBS: &str = "jobs";

/// Fails if this is an older Robin than the `wanted` one.
fn check_version(wanted: &toml::Value) -> Result<()> {
    let numbers = |text: &str| -> Option<[u32; 3]> {
        let mut all = [0; 3];
        let mut parts = text.split('.');
        for (i, part) in parts.by_ref().take(3).enumerate() {
            all[i] = part.parse().ok()?;
        }
        parts.next().is_none().then_some(all)
    };
    let own = env!("CARGO_PKG_VERSION");
    let Some((text, wanted)) = wanted.as_str().and_then(|text| Some((text, numbers(text)?))) else {
        fail!("`min_robin` is a version such as \"0.1\"");
    };
    if numbers(own).is_some_and(|own| own < wanted) {
        fail!("this workspace needs Robin {text} or newer, and this is {own}");
    }
    Ok(())
}

/// A table of a kind that only a rule can explain.
struct Instance {
    kind: String,
    name: String,
    line: usize,
    /// Each attribute with its line.
    attributes: Vec<(String, usize, toml::Value)>,
}

/// What a robin.toml has.
struct Parsed {
    /// Nothing, unless it is a root's.
    top: Top,
    targets: Targets,
    /// The targets that rules make.
    instances: Vec<Instance>,
}

fn parse(file: &str, text: &str, is_top: bool) -> Result<Parsed> {
    let located = |e: toml::de::Error| {
        let place = e.span().map_or(file.to_string(), |s| format!("{file}:{}", line(text, s.start)));
        Error(format!("{place}: {}", e.message()))
    };
    let mut table = DeTable::parse(text).map_err(located)?;
    let mut values: toml::Table = toml::from_str(text).map_err(located)?;
    if let Some(wanted) = values.get("min_robin").filter(|_| is_top) {
        let at = table.get_ref().keys().find(|key| key.get_ref() == "min_robin").map_or(0, |key| key.span().start);
        check_version(wanted).map_err(|e| Error(format!("{file}:{}: {e}", line(text, at))))?;
    }
    let mut targets = Targets::default();
    if let Some(commands) = take(&mut table, "command").map_err(located)? {
        targets.commands = commands;
    }
    for kind in Kind::ALL {
        let own: Option<Map<Settings>> = take(&mut table, kind.key()).map_err(located)?;
        targets.all.extend(own.into_iter().flatten().map(|(name, settings)| (kind, name, settings)));
    }
    if let Some(tests) = take(&mut table, "test").map_err(located)? {
        targets.tests = tests;
    }
    if let Some(products) = take(&mut table, "product").map_err(located)? {
        targets.products = products;
    }
    let is_known = |key: &str| is_top && TOP.contains(&key);
    let other: Vec<_> = table.get_ref().keys().filter(|key| !is_known(key.get_ref())).cloned().collect();
    let mut instances = Vec::new();
    for kind in other {
        let at = line(text, kind.span().start);
        let kind = kind.into_inner().to_string();
        if TOP.contains(&kind.as_str()) {
            fail!("{file}:{at}: only the robin.toml in the root of the workspace can have `{kind}`");
        }
        let spans = table.get_mut().remove(kind.as_str()).map(|v| v.into_inner());
        let (Some(DeValue::Table(spans)), Some(toml::Value::Table(mut values))) = (spans, values.remove(&kind)) else {
            fail!("{file}:{at}: unknown field `{kind}`");
        };
        for (name, value) in spans {
            let (line_of, name) = (line(text, name.span().start), name.into_inner().to_string());
            let (DeValue::Table(spans), Some(toml::Value::Table(mut values))) =
                (value.into_inner(), values.remove(&name))
            else {
                fail!("{file}:{line_of}: unknown field `{kind}`");
            };
            let attributes = spans
                .into_iter()
                .map(|(key, _)| (line(text, key.span().start), key.into_inner().to_string()))
                .filter_map(|(at, key)| values.remove(&key).map(|value| (key, at, value)))
                .collect();
            instances.push(Instance { kind: kind.clone(), name, line: line_of, attributes });
        }
    }
    let top = Top::deserialize(toml::de::Deserializer::from(table)).map_err(located)?;
    Ok(Parsed { top, targets, instances })
}

/// Takes the field `key` out of `table`, if it is there.
fn take<T: DeserializeOwned>(
    table: &mut Spanned<DeTable>,
    key: &str,
) -> std::result::Result<Option<T>, toml::de::Error> {
    let Some(value) = table.get_mut().remove(key) else { return Ok(None) };
    T::deserialize(toml::de::ValueDeserializer::from(value)).map(Some)
}

struct Place<'a> {
    file: &'a str,
    dir: &'a str,
    what: String,
    text: Option<&'a String>,
}

impl Place<'_> {
    fn error(&self, message: impl std::fmt::Display) -> Error {
        Error(format!("{}: {}: {message}", self.file, self.what))
    }
}

impl Workspace {
    /// Whether `build` has a target with this `only`.
    pub fn is_in(&self, build: &str, only: &[String]) -> bool {
        let Some(names) = self.builds.get(build) else { return false };
        only.is_empty() || only.iter().any(|name| [build, &names.platform, &names.profile].contains(&name.as_str()))
    }

    /// Makes paths relative to the root, expands globs, and types the `when` blocks.
    fn finish(&self, tree: &Tree, place: &Place, settings: &mut Settings) -> Result<()> {
        finish_paths(tree, place, &self.options, settings)?;
        let mut when = Vec::new();
        for (name, block) in std::mem::take(&mut settings.raw_when) {
            let line = place.text.map_or(String::new(), |text| format!(":{}", line(text, block.span().start)));
            let at = format!("{}{line}: {}: when.{name}", place.file, place.what);
            let typed = |table: toml::Table| -> Result<Settings> {
                let mut inner: Settings = table.try_into().map_err(|e: toml::de::Error| {
                    let message = e.message().to_string();
                    Error(format!("{at}: {message}"))
                })?;
                if !inner.raw_when.is_empty() || !inner.use_.is_empty() {
                    fail!("{at}: `when` and `use` cannot appear inside `when`");
                }
                finish_paths(tree, place, &self.options, &mut inner)?;
                Ok(inner)
            };
            if let Some(option) = self.options.get(&name) {
                for (value, inner) in block.into_inner() {
                    option.check_when(&name, &value).map_err(|e| Error(format!("{at}: {e}")))?;
                    let toml::Value::Table(inner) = inner else { fail!("{at}.{value} must be a table of settings") };
                    when.push((When::Option { name: name.clone(), value }, typed(inner)?));
                }
            } else if self.names().contains(&name) {
                when.push((When::Name(name), typed(block.into_inner())?));
            } else {
                fail!("{at}: `{name}` is not a platform, profile, build or option");
            }
        }
        // Later blocks win, so apply them in the order the layers themselves apply.
        when.sort_by_key(|(w, _)| match w {
            When::Name(n) if self.platforms.contains_key(n) => 0,
            When::Name(n) if self.profiles.contains_key(n) => 1,
            When::Name(_) => 2,
            When::Option { .. } => 3,
        });
        settings.when = when;
        let blocks = || settings.blocks();
        let left_out = self.left_out(settings);
        // What those with a list match is only known once a build is chosen.
        for pattern in blocks().flat_map(|s| s.files.keys()).filter(|p| lists(&self.options, p).next().is_none()) {
            let matcher = glob(pattern).map_err(|e| place.error(e))?;
            if !blocks().flat_map(|s| &s.sources).any(|s| matcher.is_match(s) && !left_out.contains(s)) {
                return Err(place.error(format!("files.\"{pattern}\" matches none of its sources")));
            }
        }
        Ok(())
    }

    fn names(&self) -> BTreeSet<&String> {
        self.platforms.keys().chain(self.profiles.keys()).chain(self.builds.keys()).collect()
    }

    /// `when` looks names up in one namespace, so they may not clash.
    fn check_names(&self) -> Result<()> {
        let kinds = [
            ("platform", self.platforms.keys().collect::<Vec<_>>()),
            ("profile", self.profiles.keys().collect()),
            ("build", self.builds.keys().collect()),
            ("option", self.options.keys().collect()),
        ];
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for (kind, names) in &kinds {
            for name in names {
                if let Some(other) = seen.insert(name, kind) {
                    fail!("{NAME}: `{name}` is both a {other} and a {kind}; `when.{name}` would be ambiguous");
                }
            }
        }
        Ok(())
    }

    /// Whether `{name}` stands for an option's value, a toolchain's folder or that of a dependency.
    fn is_known_early(&self, name: &str) -> bool {
        name == "root"
            || self.options.contains_key(name.strip_suffix(".index").unwrap_or(name))
            || self.fetches.contains(name)
            || self.toolchains.values().any(|t| t.links.contains_key(name))
    }

    /// Nor may the names that can be in braces.
    fn check_placeholders(&self) -> Result<()> {
        let folders: BTreeSet<&String> = self.toolchains.values().flat_map(|t| t.links.keys()).collect();
        let is_program = |l: &Library| matches!(l.kind, Kind::Executable | Kind::Plugin);
        let programs = self.libraries.iter().filter(|(_, l)| is_program(l)).map(|(name, _)| name);
        let lists = self.libraries.iter().filter(|(_, l)| l.kind == Kind::LinkList).map(|(name, _)| name);
        let kinds: [(&str, Vec<&String>); 7] = [
            ("an option", self.options.keys().collect()),
            ("a toolchain's folder", folders.into_iter().collect()),
            ("a dependency", self.fetches.iter().collect()),
            ("a command", self.commands.keys().collect()),
            ("a tool", self.tools.keys().collect()),
            ("a program", programs.collect()),
            ("a link list", lists.collect()),
        ];
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for (kind, names) in &kinds {
            for name in names {
                if ["root", JOBS].contains(&name.as_str()) || BUILT_IN.contains(&name.as_str()) {
                    fail!("`{name}` cannot be the name of {kind}, since `{{{name}}}` is Robin's own");
                }
                if let Some(other) = seen.insert(name, kind) {
                    fail!("`{name}` is both {other} and {kind}; `{{{name}}}` would be ambiguous");
                }
            }
        }
        Ok(())
    }

    /// Checks each preset that `uses` names, and those that they use themselves.
    fn check_uses(&self, uses: &[String], check: impl Fn(&Settings) -> Result<()>) -> Result<()> {
        let mut pending: Vec<&String> = uses.iter().rev().collect();
        let mut seen = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if seen.insert(name) {
                let Some(preset) = self.presets.get(name) else { fail!("there is no preset `{name}`") };
                check(preset).map_err(|e| Error(format!("preset `{name}`: {e}")))?;
                pending.extend(&preset.use_);
            }
        }
        Ok(())
    }

    /// Whether some target has each file that a rule wants to see used.
    fn check_claims(&self, rules: &Rules, files: &[String]) -> Result<()> {
        let mut claimed: BTreeSet<&String> = BTreeSet::new();
        for library in self.libraries.values() {
            let left_out = self.left_out(&library.settings);
            let all = library.settings.blocks().flat_map(|s| &s.sources);
            claimed.extend(all.filter(|source| !left_out.contains(source)));
        }
        for (name, rule) in &rules.all {
            for pattern in &rule.must_be_claimed {
                let matcher = glob(pattern).map_err(|e| Error(format!("rule `{name}`: {e}")))?;
                if let Some(file) = files.iter().find(|f| matcher.is_match(f) && !claimed.contains(f)) {
                    fail!("{file}: no target has this as a source, which rule `{name}` asks for");
                }
            }
        }
        Ok(())
    }

    /// `settings` and the presets that it uses, also through others.
    fn with_presets<'a>(&'a self, settings: &'a Settings) -> Vec<&'a Settings> {
        let mut all = vec![settings];
        let mut seen = BTreeSet::new();
        let mut next = 0;
        while let Some(settings) = all.get(next).copied() {
            // One that there is not is complained of elsewhere.
            all.extend(
                settings.use_.iter().filter(|name| seen.insert(*name)).filter_map(|name| self.presets.get(name)),
            );
            next += 1;
        }
        all
    }

    /// The sources that a target leaves out in every build.
    fn left_out<'a>(&'a self, settings: &'a Settings) -> BTreeSet<&'a String> {
        self.with_presets(settings).into_iter().flat_map(|s| s.left_out()).collect()
    }

    /// Whether all that a target excludes would be among its sources otherwise. Those may come from its presets, and so
    /// may an `exclude`.
    fn check_excludes(&self, settings: &Settings) -> Result<()> {
        let all = self.with_presets(settings);
        let blocks = || all.iter().flat_map(|s| s.blocks());
        if blocks().all(|block| block.excluded.is_empty()) {
            return Ok(());
        }
        let sources: BTreeSet<&String> = blocks().flat_map(|block| &block.sources).collect();
        match blocks().flat_map(|b| &b.excluded).find(|e| !e.files.iter().any(|file| sources.contains(file))) {
            Some(found) => fail!("exclude: {} takes none of its sources away", found.entry),
            None => Ok(()),
        }
    }

    fn check_references(&self) -> Result<()> {
        self.check_placeholders()?;
        let platforms = self.platforms.iter().map(|(name, p)| (format!("platform `{name}`"), &p.use_));
        let profiles = self.profiles.iter().map(|(name, p)| (format!("profile `{name}`"), &p.use_));
        for (what, uses) in platforms.chain(profiles) {
            let checked = self.check_uses(uses, |preset| preset.check_common());
            checked.map_err(|e| Error(format!("{NAME}: {what}: {e}")))?;
        }
        for (name, platform) in &self.platforms {
            known(&self.toolchains, "toolchain", &platform.toolchain, NAME, &format!("platform `{name}`"))?;
        }
        for (name, profile) in &self.profiles {
            let extra =
                [("sanitize_ignore", profile.sanitize_ignore.is_some()), ("sanitize_all", profile.sanitize_all)];
            if let Some((key, _)) = extra.iter().find(|(_, given)| *given && profile.sanitize.is_empty()) {
                fail!("{NAME}: profile `{name}`: `{key}` needs `sanitize`");
            }
        }
        for (name, option) in &self.options {
            option.check(name, &option.default).map_err(|e| Error(format!("{NAME}: `default`: {e}")))?;
        }
        for (name, build) in &self.builds {
            let what = format!("build `{name}`");
            known(&self.platforms, "platform", &build.platform, NAME, &what)?;
            known(&self.profiles, "profile", &build.profile, NAME, &what)?;
            for (option, value) in &build.options {
                let checked = self.option(option).and_then(|o| o.check(option, value));
                checked.map_err(|e| Error(format!("{NAME}: {what}: {e}")))?;
            }
        }
        for (name, toolchain) in &self.toolchains {
            if let Some(command) = toolchain.std.as_ref().and_then(|s| s.command.as_ref()) {
                known(&self.commands, "command", command, NAME, &format!("toolchain `{name}`"))?;
            }
        }
        let mut outputs: BTreeMap<String, String> = BTreeMap::new();
        for (name, library) in &self.libraries {
            let file = library.output(name);
            let what = format!("the output of {} `{name}`", library.kind);
            if let Some(other) = outputs.insert(file.clone(), what) {
                fail!("{}: {} `{name}`: `{file}` is {other} too", library.file, library.kind);
            }
        }
        for (name, test) in &self.tests {
            self.check_only(&test.only).map_err(|e| Error(format!("{}: test `{name}`: {e}", test.file)))?;
            if let Some(output) = &test.output
                && let Some(other) = outputs.insert(output.clone(), format!("an output of test `{name}`"))
            {
                // Another test's, or that of a target.
                let too = if other.starts_with("an ") { " too" } else { "" };
                fail!("{}: test `{name}`: `{output}` is {other}{too}", test.file);
            }
            if test.timeout == 0 {
                fail!("{}: test `{name}`: `timeout` is a number of seconds above 0", test.file);
            }
            let is_executable = self.libraries.get(&test.run).is_some_and(|l| l.kind == Kind::Executable);
            if !is_executable && !self.tools.contains_key(&test.run) {
                fail!("{}: test `{name}`: there is no executable or tool `{}`", test.file, test.run);
            }
        }
        for (name, product) in &self.products {
            let wrong = |e: String| Err(Error(format!("{}: product `{name}`: {e}", product.file)));
            self.check_only(&product.only).or_else(|e| wrong(e.0))?;
            if self.whole {
                product.check_names(name, self)?;
            }
            for output in &product.outputs {
                let Some(other) = outputs.insert(output.clone(), format!("an output of product `{name}`")) else {
                    continue;
                };
                match other.strip_prefix("an output of product ") {
                    Some(other) => fail!("{}: products {other} and `{name}` both write `{output}`", product.file),
                    None => wrong(format!("`{output}` is {other}"))?,
                }
            }
        }
        for (output, whose) in &outputs {
            let folders = output.match_indices('/').map(|(at, _)| &output[..at]);
            let is_product = |whose: &str| whose.contains(" product `");
            for (folder, other) in folders.filter_map(|folder| outputs.get_key_value(folder)) {
                if is_product(whose) || is_product(other) {
                    fail!("`{output}`, {whose}, is inside `{folder}`, which is {other}");
                }
            }
        }
        for output in self.tests.values().filter_map(|test| test.output.as_ref()) {
            let mut folders = output.match_indices('/').map(|(at, _)| &output[..at]);
            if let Some((folder, whose)) = folders.find_map(|folder| outputs.get_key_value(folder)) {
                fail!("a test's output `{output}` is inside `{folder}`, which is {whose}");
            }
        }
        for (name, library) in &self.libraries {
            let checked = self
                .check_uses(&library.settings.use_, |preset| preset.check_user(library.kind))
                .and_then(|()| self.check_excludes(&library.settings));
            checked.map_err(|e| Error(format!("{}: {} `{name}`: {e}", library.file, library.kind)))?;
        }
        let owners = self.presets.iter().map(|(n, s)| (NAME, format!("preset `{n}`"), s));
        let owners = owners.chain(self.libraries.iter().map(|(n, l)| {
            let what = format!("{} `{n}`", l.kind);
            (l.file.as_str(), what, &l.settings)
        }));
        for (file, what, settings) in owners {
            self.check_only(&settings.only).map_err(|e| Error(format!("{file}: {what}: {e}")))?;
            for preset in &settings.use_ {
                known(&self.presets, "preset", preset, file, &what)?;
            }
            if let Some(original) = &settings.variant_of {
                match self.libraries.get(original).filter(|l| l.kind == Kind::Library) {
                    None => fail!("{file}: {what}: there is no library `{original}`"),
                    Some(l) if l.settings.variant_of.is_some() => {
                        fail!("{file}: {what}: `{original}` is a variant itself")
                    }
                    Some(_) => {}
                }
            }
            for block in settings.blocks() {
                let deps = block.deps.iter().chain(&block.private_deps);
                for dep in deps.chain(&block.compile_deps).chain(&block.link_deps).chain(&block.link_whole) {
                    known(&self.libraries, "library", dep, file, &what)?;
                    let kind = self.libraries[dep].kind;
                    if kind.is_linked() {
                        let article = if kind == Kind::Executable { "an" } else { "a" };
                        fail!("{file}: {what}: `{dep}` is {article} {kind}, which nothing can depend on");
                    }
                }
            }
        }
        Ok(())
    }

    fn check_only(&self, only: &[String]) -> Result<()> {
        let names = self.names();
        match only.iter().find(|name| !names.contains(name)) {
            Some(name) => fail!("only: `{name}` is not a platform, profile or build"),
            None => Ok(()),
        }
    }

    pub fn option(&self, name: &str) -> Result<&Choice> {
        match self.options.get(name) {
            None => fail!("there is no option `{name}`"),
            Some(option) => Ok(option),
        }
    }
}

fn known<T>(names: &Map<T>, kind: &str, name: &str, file: &str, what: &str) -> Result<()> {
    if names.contains_key(name) {
        return Ok(());
    }
    fail!("{file}: {what}: there is no {kind} `{name}`")
}

/// The options in `text`'s braces that are lists, each with its braces.
pub fn lists<'a>(options: &'a Map<Choice>, text: &'a str) -> impl Iterator<Item = (&'a String, String)> {
    let lists = options.iter().filter(|(_, option)| matches!(option.default, Value::List(_)));
    lists.map(|(name, _)| (name, format!("{{{name}}}"))).filter(move |(_, braces)| text.contains(braces))
}

fn finish_paths(tree: &Tree, place: &Place, options: &Map<Choice>, settings: &mut Settings) -> Result<()> {
    let mut sources = Vec::new();
    for entry in std::mem::take(&mut settings.sources) {
        for Found { entry, files } in tree.found(place.dir, &entry).map_err(|e| place.error(format!("sources: {e}")))? {
            if files.iter().all(|file| files::is_header(file)) {
                let why = "a header is compiled as a part of what includes it";
                return Err(place.error(format!("sources: {entry} finds only headers; {why}")));
            }
            sources.extend(files);
        }
    }
    for entry in &settings.exclude {
        settings.excluded.extend(tree.found(place.dir, entry).map_err(|e| place.error(format!("exclude: {e}")))?);
    }
    let mut seen = BTreeSet::new();
    sources.retain(|file| seen.insert(file.clone()));
    settings.sources = sources;
    let public = &mut settings.public;
    for list in [
        &mut settings.include_dirs,
        &mut settings.system_include_dirs,
        &mut public.include_dirs,
        &mut public.system_include_dirs,
    ] {
        for path in list {
            *path = inside(place.dir, path).map_err(|e| place.error(e))?;
        }
    }
    let files = std::mem::take(&mut settings.files);
    for (mut pattern, value) in files {
        // Otherwise it would count as a folder for generated files, which is not in the manifest's.
        if pattern.starts_with('{') && lists(options, &pattern).next().is_some() {
            pattern.insert_str(0, "./");
        }
        settings.files.insert(inside(place.dir, &pattern).map_err(|e| place.error(e))?, value);
    }
    Ok(())
}

/// `path`, written in a manifest in `dir`, relative to the root. `\` is a separator on every system.
fn inside(dir: &str, path: &str) -> Result<String> {
    files::join(dir, &path.replace('\\', "/")).ok_or_else(|| Error(format!("`{path}` is outside the workspace")))
}

/// `*` stops at `/`; `**` does not.
pub fn glob(pattern: &str) -> Result<globset::GlobMatcher> {
    match GlobBuilder::new(pattern).literal_separator(true).build() {
        Ok(glob) => Ok(glob.compile_matcher()),
        Err(e) => fail!("bad pattern `{pattern}`: {e}"),
    }
}

struct Tree {
    root: PathBuf,
    files: Vec<String>,
    /// Folders that hold a robin.toml.
    manifests: BTreeSet<String>,
}

impl Tree {
    fn new(root: &Path, files: Vec<String>) -> Tree {
        let manifests = files
            .iter()
            .filter_map(|f| f.strip_suffix(NAME))
            .filter(|dir| dir.is_empty() || dir.ends_with('/'))
            .map(|dir| dir.trim_end_matches('/').to_string())
            .collect();
        Tree { root: root.into(), files, manifests }
    }

    /// What an entry of a target's `sources` or `exclude` stands for, which are several if it is a list.
    fn found(&self, dir: &str, entry: &str) -> Result<Vec<Found>> {
        let Some(list) = entry.strip_prefix('@') else {
            let files = self.expand(dir, &[entry.to_string()])?;
            return Ok(vec![Found { entry: format!("`{entry}`"), files }]);
        };
        let file = inside(dir, list)?;
        let text = read(&self.root, &file)?;
        let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
        let mut all = Vec::new();
        for (number, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = format!("{file}:{}: ", number + 1);
            let files = self.listed(folder, self.owner(&file), line).map_err(|e| Error(format!("{at}{e}")))?;
            all.push(Found { entry: format!("{at}`{line}`"), files });
        }
        if all.is_empty() {
            fail!("`{entry}` lists nothing");
        }
        Ok(all)
    }

    /// The files that a line of a list in `folder` stands for. `owner` is where the robin.toml for that folder is.
    fn listed(&self, folder: &str, owner: &str, line: &str) -> Result<Vec<String>> {
        if line.starts_with('@') {
            fail!("`{line}`: a list cannot name another");
        }
        let Some(below) = line.strip_suffix(['/', '\\']) else { return self.search(folder, owner, line) };
        let below = format!("{}/", inside(folder, below)?);
        let is_source = |file: &&String| Language::of(file).is_some() && self.owner(file) == owner;
        let files: Vec<_> = self.files.iter().filter(|f| f.starts_with(&below)).filter(is_source).cloned().collect();
        if files.is_empty() {
            fail!("`{line}` has no sources{}", self.why_none(&below));
        }
        Ok(files)
    }

    /// The files `patterns` name, in the order listed. A glob stops at folders with a robin.toml of their own; a plain
    /// path may go anywhere in the workspace.
    fn expand(&self, dir: &str, patterns: &[String]) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for pattern in patterns {
            found.extend(self.search(dir, dir, pattern)?);
        }
        let mut seen = BTreeSet::new();
        found.retain(|f| seen.insert(f.clone()));
        Ok(found)
    }

    /// The files that `pattern`, which starts from `dir`, names in the part of the workspace that is `owner`'s.
    fn search(&self, dir: &str, owner: &str, pattern: &str) -> Result<Vec<String>> {
        let path = inside(dir, pattern)?;
        // The list leaves out hidden folders, but a path that names one is meant.
        if path.starts_with('{') || self.files.binary_search(&path).is_ok() || self.root.join(&path).is_file() {
            return Ok(vec![path]);
        }
        let matcher = glob(&path)?;
        let found: Vec<_> =
            self.files.iter().filter(|f| matcher.is_match(f) && self.owner(f) == owner).cloned().collect();
        if found.is_empty() {
            fail!("`{pattern}` matches no file{}", self.why_none(&path));
        }
        Ok(found)
    }

    /// The reason why nothing is found at `path`, if it is one of Robin's own.
    fn why_none(&self, path: &str) -> &'static str {
        if path.split('/').any(|part| part.starts_with('.') || part == "target") {
            " (patterns do not search hidden folders or Cargo's `target` folders)"
        } else if self.manifests.contains(path.trim_end_matches('/')) {
            " (patterns do not search folders with a robin.toml of their own)"
        } else {
            ""
        }
    }

    /// The nearest folder above `file` that has a robin.toml.
    fn owner<'a>(&self, file: &'a str) -> &'a str {
        let mut dir = file;
        while let Some((parent, _)) = dir.rsplit_once('/') {
            if self.manifests.contains(parent) {
                return parent;
            }
            dir = parent;
        }
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compiler_is_told_by_its_name() {
        assert_eq!(CompilerName::new("clang++").unwrap(), CompilerName::Clang);
        for (program, archiver) in
            [("g++", "gcc-ar"), ("g++-16", "gcc-ar-16"), ("arm-none-eabi-g++", "arm-none-eabi-gcc-ar")]
        {
            let compiler = CompilerName::new(program).unwrap();
            assert_eq!(compiler, CompilerName::Gcc { program: program.into() });
            assert_eq!(compiler.archiver(), archiver);
        }
        // Only the last `g++` is the compiler's.
        assert_eq!(CompilerName::new("g++-for-g++").unwrap().archiver(), "g++-for-gcc-ar");
        assert_eq!(CompilerName::Clang.archiver(), "llvm-ar");
        for (wrong, why) in [
            ("clang++-23", "`root`"),
            ("clang", "`root`"),
            ("arm-clang++", "`root`"),
            ("", "without a folder"),
            ("bin/g++", "without a folder"),
            ("bin\\g++", "without a folder"),
            ("/usr/bin/clang++", "without a folder"),
            ("gcc", "`g++`"),
            ("c++", "`g++`"),
        ] {
            let said = CompilerName::new(wrong).unwrap_err().to_string();
            assert!(said.contains(why), "{wrong}: {said}");
        }
    }
}
