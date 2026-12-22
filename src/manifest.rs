//! `robin.toml`: its types, and loading every one in a workspace.
use crate::{Error, Result, fail, files};
use globset::GlobBuilder;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml::Spanned;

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
    pub commands: Map<Command>,
    pub libraries: Map<Library>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Toolchain {
    pub root: String,
    /// An environment variable that overrides `root`.
    pub root_env: Option<String>,
    #[serde(default)]
    pub links: Map<String>,
    pub sysroot: Option<String>,
    #[serde(default)]
    pub flags: Vec<String>,
    pub std: Option<Std>,
}

/// Where `import std` comes from.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Std {
    /// A `*.modules.json`, or `auto` to ask clang for the library's own.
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
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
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
    /// What each intent means in this profile.
    #[serde(default)]
    pub speed: Vec<String>,
    #[serde(default)]
    pub size: Vec<String>,
    #[serde(default)]
    pub debug: Vec<String>,
    pub lto: Option<Lto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lto {
    Thin,
    Full,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub values: Vec<String>,
    pub default: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub platform: String,
    pub profile: String,
    #[serde(default)]
    pub options: Map<String>,
}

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

/// What becomes of a target's objects.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Library,
    Executable,
}

pub struct Library {
    pub kind: Kind,
    /// The folder of its robin.toml, relative to the root; empty at the root.
    pub dir: String,
    /// The robin.toml it came from, for messages.
    pub file: String,
    pub settings: Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    Speed,
    Size,
    Debug,
}

/// What a library, a preset or a `when` block can say. Paths are relative to the root once loaded.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    #[serde(rename = "use")]
    pub use_: Vec<String>,
    pub sources: Vec<String>,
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
    /// Given to the link of every executable that this is part of.
    pub link_flags: Vec<String>,
    /// Libraries of the system's, without the `lib` and the ending.
    pub system_libs: Vec<String>,
    pub optimize: Option<Intent>,
    pub public: Public,
    pub files: Map<FileSettings>,
    #[serde(rename = "when")]
    raw_when: Map<Spanned<toml::Table>>,
    #[serde(skip)]
    pub when: Vec<(When, Settings)>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Public {
    pub defines: Vec<String>,
    pub include_dirs: Vec<String>,
    pub system_include_dirs: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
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

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RootFile {
    toolchain: Map<Toolchain>,
    platform: Map<Platform>,
    profile: Map<Profile>,
    preset: Map<Settings>,
    option: Map<Choice>,
    build: Map<Build>,
    tool: Map<Tool>,
    command: Map<Command>,
    library: Map<Settings>,
    executable: Map<Settings>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct NestedFile {
    command: Map<Command>,
    library: Map<Settings>,
    executable: Map<Settings>,
}

const NAME: &str = "robin.toml";
const UNSUPPORTED: [&str; 5] = ["test", "plugin", "cargo", "fetch", "rule"];

pub fn load(root: &Path) -> Result<Workspace> {
    let root = match std::fs::canonicalize(root) {
        Ok(root) => plain(root),
        Err(e) => fail!("cannot open {}: {e}", root.display()),
    };
    if !root.join(NAME).is_file() {
        fail!("no {NAME} in {}", root.display());
    }
    let tree = Tree::new(&root, files::walk(&root)?);
    let mut texts: Map<String> = BTreeMap::new();
    let mut targets: Map<String> = BTreeMap::new();
    let mut libraries = BTreeMap::new();
    let mut commands = BTreeMap::new();
    let mut top = RootFile::default();
    for dir in &tree.manifests {
        let file = under(dir, NAME);
        let text = match std::fs::read_to_string(root.join(&file)) {
            Ok(text) => text,
            Err(e) => fail!("{file}: {e}"),
        };
        let nested = if dir.is_empty() {
            top = parse(&file, &text)?;
            NestedFile {
                command: std::mem::take(&mut top.command),
                library: std::mem::take(&mut top.library),
                executable: std::mem::take(&mut top.executable),
            }
        } else {
            parse(&file, &text)?
        };
        for name in nested.command.keys().chain(nested.library.keys()).chain(nested.executable.keys()) {
            if let Some(other) = targets.insert(name.clone(), file.clone()) {
                fail!("target `{name}` is declared in both {other} and {file}");
            }
        }
        for (name, mut command) in nested.command {
            let at = |e: Error| Error(format!("{file}: command `{name}`: {e}"));
            command.inputs = tree.expand(dir, &command.inputs).map_err(at)?;
            commands.insert(name, command);
        }
        for (kind, targets) in [(Kind::Library, nested.library), (Kind::Executable, nested.executable)] {
            for (name, settings) in targets {
                libraries.insert(name, Library { kind, dir: dir.clone(), file: file.clone(), settings });
            }
        }
        texts.insert(file, text);
    }
    let mut ws = Workspace {
        root,
        toolchains: top.toolchain,
        platforms: top.platform,
        profiles: top.profile,
        presets: BTreeMap::new(),
        options: top.option,
        builds: top.build,
        tools: top.tool,
        commands,
        libraries: BTreeMap::new(),
    };
    ws.check_names()?;
    for (name, mut settings) in top.preset {
        let place = Place { file: NAME, dir: "", what: format!("preset `{name}`"), text: &texts[NAME] };
        ws.finish(&tree, &place, &mut settings)?;
        ws.presets.insert(name, settings);
    }
    for (name, mut library) in libraries {
        let place = Place {
            file: &library.file,
            dir: &library.dir,
            what: format!("{} `{name}`", library.kind),
            text: &texts[&library.file],
        };
        ws.finish(&tree, &place, &mut library.settings)?;
        ws.libraries.insert(name, library);
    }
    ws.check_references()?;
    Ok(ws)
}

/// Windows' canonical paths start with `\\?\`, which clang does not accept.
pub fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(p) if !p.starts_with("UNC") => PathBuf::from(p),
        _ => path,
    }
}

fn under(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn line(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1
}

fn parse<T: DeserializeOwned>(file: &str, text: &str) -> Result<T> {
    let located = |e: toml::de::Error| {
        let place = e.span().map_or(file.to_string(), |s| format!("{file}:{}", line(text, s.start)));
        Error(format!("{place}: {}", e.message()))
    };
    let table: toml::Table = toml::from_str(text).map_err(located)?;
    if let Some(kind) = UNSUPPORTED.iter().find(|kind| table.contains_key(**kind)) {
        fail!("{file}: `{kind}` targets are not supported");
    }
    toml::from_str(text).map_err(located)
}

struct Place<'a> {
    file: &'a str,
    dir: &'a str,
    what: String,
    text: &'a str,
}

impl Place<'_> {
    fn error(&self, message: impl std::fmt::Display) -> Error {
        Error(format!("{}: {}: {message}", self.file, self.what))
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Library => "library",
            Kind::Executable => "executable",
        })
    }
}

impl Workspace {
    /// Makes paths relative to the root, expands globs, and types the `when` blocks.
    fn finish(&self, tree: &Tree, place: &Place, settings: &mut Settings) -> Result<()> {
        finish_paths(tree, place, settings)?;
        let mut when = Vec::new();
        for (name, block) in std::mem::take(&mut settings.raw_when) {
            let at = format!("{}:{}: {}: when.{name}", place.file, line(place.text, block.span().start), place.what);
            let typed = |table: toml::Table| -> Result<Settings> {
                let mut inner: Settings = table.try_into().map_err(|e: toml::de::Error| {
                    let message = e.message().to_string();
                    Error(format!("{at}: {message}"))
                })?;
                if !inner.raw_when.is_empty() || !inner.use_.is_empty() {
                    fail!("{at}: `when` and `use` cannot appear inside `when`");
                }
                finish_paths(tree, place, &mut inner)?;
                Ok(inner)
            };
            if let Some(option) = self.options.get(&name) {
                for (value, inner) in block.into_inner() {
                    if !option.values.contains(&value) {
                        fail!("{at}: option `{name}` has no value `{value}` (it has {})", option.values.join(", "));
                    }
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
        let blocks = || std::iter::once(&*settings).chain(settings.when.iter().map(|(_, s)| s));
        for pattern in blocks().flat_map(|s| s.files.keys()) {
            let matcher = glob(pattern).map_err(|e| place.error(e))?;
            if !blocks().flat_map(|s| &s.sources).any(|s| matcher.is_match(s)) {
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

    fn check_references(&self) -> Result<()> {
        for (name, platform) in &self.platforms {
            known(&self.toolchains, "toolchain", &platform.toolchain, NAME, &format!("platform `{name}`"))?;
        }
        for (name, option) in &self.options {
            if !option.values.contains(&option.default) {
                fail!("{NAME}: option `{name}`: its default `{}` is not one of its values", option.default);
            }
        }
        for (name, build) in &self.builds {
            let what = format!("build `{name}`");
            known(&self.platforms, "platform", &build.platform, NAME, &what)?;
            known(&self.profiles, "profile", &build.profile, NAME, &what)?;
            for (option, value) in &build.options {
                self.check_option(option, value).map_err(|e| Error(format!("{NAME}: {what}: {e}")))?;
            }
        }
        for (name, toolchain) in &self.toolchains {
            if let Some(command) = toolchain.std.as_ref().and_then(|s| s.command.as_ref()) {
                known(&self.commands, "command", command, NAME, &format!("toolchain `{name}`"))?;
            }
        }
        let owners = self.presets.iter().map(|(n, s)| (NAME, format!("preset `{n}`"), s));
        let owners = owners.chain(self.libraries.iter().map(|(n, l)| {
            let what = format!("{} `{n}`", l.kind);
            (l.file.as_str(), what, &l.settings)
        }));
        for (file, what, settings) in owners {
            for preset in &settings.use_ {
                known(&self.presets, "preset", preset, file, &what)?;
            }
            for block in std::iter::once(settings).chain(settings.when.iter().map(|(_, s)| s)) {
                let deps = block.deps.iter().chain(&block.private_deps);
                for dep in deps.chain(&block.compile_deps).chain(&block.link_deps) {
                    known(&self.libraries, "library", dep, file, &what)?;
                    if self.libraries[dep].kind != Kind::Library {
                        fail!("{file}: {what}: `{dep}` is an executable, which nothing can depend on");
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `value` is one that option `name` takes.
    pub fn check_option(&self, name: &str, value: &str) -> Result<()> {
        match self.options.get(name) {
            None => fail!("there is no option `{name}`"),
            Some(o) if !o.values.iter().any(|v| v == value) => {
                fail!("option `{name}` has no value `{value}` (it has {})", o.values.join(", "))
            }
            Some(_) => Ok(()),
        }
    }
}

fn known<T>(names: &Map<T>, kind: &str, name: &str, file: &str, what: &str) -> Result<()> {
    if names.contains_key(name) {
        return Ok(());
    }
    fail!("{file}: {what}: there is no {kind} `{name}`")
}

fn finish_paths(tree: &Tree, place: &Place, settings: &mut Settings) -> Result<()> {
    settings.sources = tree.expand(place.dir, &settings.sources).map_err(|e| place.error(e))?;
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
    for (pattern, value) in files {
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

    /// The files `patterns` name, in the order listed. A glob stops at folders with a robin.toml of their own; a plain
    /// path may go anywhere in the workspace.
    fn expand(&self, dir: &str, patterns: &[String]) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for pattern in patterns {
            let path = inside(dir, pattern)?;
            if path.starts_with('{') {
                found.push(path);
                continue;
            }
            // The list leaves out hidden folders, but a path that names one is meant.
            if self.files.binary_search(&path).is_ok() || self.root.join(&path).is_file() {
                found.push(path);
                continue;
            }
            let matcher = glob(&path)?;
            let before = found.len();
            found.extend(self.files.iter().filter(|f| matcher.is_match(f) && self.owner(f) == dir).cloned());
            if found.len() == before {
                let skipped = path.split('/').any(|part| part.starts_with('.') || part == "target");
                let why =
                    if skipped { " (patterns do not search hidden folders or Cargo's `target` folders)" } else { "" };
                fail!("`{pattern}` matches no file{why}");
            }
        }
        let mut seen = BTreeSet::new();
        found.retain(|f| seen.insert(f.clone()));
        Ok(found)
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
