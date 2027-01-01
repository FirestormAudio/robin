//! Turns the manifests and a build name into compile units with their flags.
use crate::compiler::Compiler;
use crate::flags::{TAKES_VALUE, includes_file};
use crate::manifest::{
    BUILT_IN, Command, CompilerName, Declared, Intent, JOBS, Kind, Lto, OUT, Platform, Product, Profile, Public,
    Settings, Std, Test, Value, When, Workspace, glob, lists,
};
use crate::{Error, Result, fail, files, layout};
use globset::GlobMatcher;
use std::collections::{BTreeMap, BTreeSet};

/// What a source is written in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Language {
    #[default]
    Cxx,
    C,
    /// Assembly, as the assembler reads it.
    Asm,
    /// Assembly that goes through the preprocessor first.
    PreprocessedAsm,
}

impl Language {
    pub const ALL: [Language; 4] = [Language::Cxx, Language::C, Language::Asm, Language::PreprocessedAsm];

    /// Told from the file's extension, in which case counts.
    pub fn of(path: &str) -> Option<Language> {
        Some(match files::name(path).rsplit_once('.')?.1 {
            "cpp" | "cc" | "cxx" | "c++" | "cppm" | "ccm" | "cxxm" => Language::Cxx,
            "c" => Language::C,
            "s" => Language::Asm,
            "S" => Language::PreprocessedAsm,
            _ => return None,
        })
    }
}

/// One source, and the flags its own build gives it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unit {
    pub library: String,
    pub source: String,
    pub language: Language,
    /// Flags a module this unit imports must also be built with.
    pub context_flags: Vec<String>,
    /// Defines, include folders and included files: they stay with the source, whoever it is compiled for.
    pub local_flags: Vec<String>,
    /// Whether it has settings of its own, which keep it out of batches.
    pub special: bool,
    /// Whether a command that it needs failed, and the run goes on without it.
    pub broken: bool,
}

/// A target made of units: a library or an executable.
#[derive(Debug, Default, Clone)]
pub struct Library {
    pub name: String,
    pub kind: Kind,
    pub units: Vec<Unit>,
    /// The libraries it lists itself.
    pub deps: Vec<String>,
    /// Those whose modules it may import, and the originals of the variants among them.
    pub visible: BTreeSet<String>,
    /// The library that this is compiled again from, with other flags.
    pub variant_of: Option<String>,
    /// The robin.toml it came from, for messages.
    pub file: String,
    pub declared: Declared,
    /// The libraries it lists itself that an executable must link along with it.
    pub links: Vec<String>,
    /// Those of them of which it gets every object.
    pub whole: Vec<String>,
    /// The include folders it names itself, for its own sources or for others.
    pub include_dirs: Vec<String>,
    pub link_flags: Vec<String>,
    pub system_libs: Vec<String>,
    /// How many sources go in a batch, if any do.
    pub unity: Option<usize>,
    /// How Cargo builds it, if it does.
    pub cargo: Option<Cargo>,
    /// What its file is called, if it is a program or a plugin.
    pub output: String,
    /// Whether a command that its link needs failed, and the run goes on without it.
    pub broken: bool,
}

#[derive(Debug, Clone)]
pub struct Cargo {
    /// Where to run Cargo, relative to the root.
    pub dir: String,
    pub package: String,
    pub profile: String,
    pub features: Vec<String>,
    pub target: Option<String>,
}

/// `{name}` for a command, a tool or `{cxx}` is still in the strings here: its value is known only once it has run.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub build: String,
    pub profile: String,
    pub toolchain: String,
    /// The toolchain's.
    pub compiler: CompilerName,
    /// Every option's value.
    pub options: BTreeMap<String, Value>,
    /// Dependencies come before the libraries that use them.
    pub libraries: Vec<Library>,
    /// The targets that this build does not have, and which names do.
    pub elsewhere: BTreeMap<String, Vec<String>>,
    pub commands: BTreeMap<String, Command>,
    pub std: Option<Std>,
    /// The platform's and profile's flags for C++, which `import std` starts from.
    pub platform_flags: Vec<String>,
    /// What the objects of the `std` modules are compiled with.
    pub std_flags: Vec<String>,
    /// Whether to plan for those objects although no program is asked for.
    pub std_is_linked: bool,
    /// The platform, for messages, and what its programs run with: a program and its first arguments, or nothing.
    pub platform: String,
    pub emulator: Vec<String>,
    /// The platform's and profile's flags for linking.
    pub link_flags: Vec<String>,
    pub tests: BTreeMap<String, Test>,
    /// With all but the programs, link lists, tools, `{out}` and `{jobs}` filled in.
    pub products: BTreeMap<String, Product>,
}

impl Resolved {
    /// Fails if this build cannot run the command `name`. `{clang}` is asked of those that run, as a workspace with
    /// toolchains of both kinds can have commands that only its Clang builds use.
    pub fn check_command(&self, name: &str) -> Result<()> {
        let gcc = matches!(self.compiler, CompilerName::Gcc { .. });
        if gcc && self.commands[name].run.iter().any(|arg| arg.contains("{clang}")) {
            let toolchain = &self.toolchain;
            fail!("`{{clang}}` is Clang, and toolchain `{toolchain}` is GCC; `{{cxx}}` is the compiler of either");
        }
        Ok(())
    }

    pub fn library(&self, name: &str) -> &Library {
        self.libraries.iter().find(|l| l.name == name).expect("dependencies are checked on loading")
    }

    /// Fails if `name` is a target of other builds only.
    pub fn check_has(&self, name: &str) -> Result<()> {
        match self.elsewhere.get(name) {
            Some(only) => Err(not_here(name, &self.build, only)),
            None => Ok(()),
        }
    }

    /// The libraries that `name` is linked with, each before those it needs itself. A variant is in the place of its
    /// original.
    pub fn linked(&self, name: &str) -> Vec<&Library> {
        let found = self.needed(name);
        let used = || self.libraries.iter().filter(|l| found.contains(l.name.as_str()));
        let variants: BTreeMap<&str, &Library> = used().filter_map(|l| Some((l.variant_of.as_deref()?, l))).collect();
        let is_original = |l: &&Library| l.variant_of.is_none();
        let placed = self.libraries.iter().rev().filter(is_original).filter_map(|l| {
            variants.get(l.name.as_str()).copied().or_else(|| found.contains(l.name.as_str()).then_some(l))
        });
        placed.collect()
    }

    /// Fails if a program would get two variants of one library.
    fn check_variants(&self) -> Result<()> {
        if self.libraries.iter().all(|l| l.variant_of.is_none()) {
            return Ok(());
        }
        for program in self.libraries.iter().filter(|l| l.kind.is_linked()) {
            let mut variants: BTreeMap<&str, &str> = BTreeMap::new();
            for name in self.needed(&program.name) {
                if let Some(original) = &self.library(name).variant_of
                    && let Some(other) = variants.insert(original, name)
                {
                    fail!(
                        "{}: {} `{}` gets two variants of `{original}`, `{other}` and `{name}`",
                        program.file,
                        program.kind,
                        program.name
                    );
                }
            }
        }
        Ok(())
    }

    /// All libraries that `name` and those it needs list.
    fn needed(&self, name: &str) -> BTreeSet<&str> {
        let mut found = BTreeSet::new();
        let mut pending: Vec<&str> = self.library(name).links.iter().map(|l| l.as_str()).collect();
        while let Some(name) = pending.pop() {
            if found.insert(name) {
                pending.extend(self.library(name).links.iter().map(|l| l.as_str()));
            }
        }
        found
    }
}

pub fn resolve(ws: &Workspace, build: &str, overrides: &BTreeMap<String, String>) -> Result<Resolved> {
    let Some(chosen) = ws.builds.get(build) else {
        let known = ws.builds.keys().cloned().collect::<Vec<_>>().join(", ");
        fail!("there is no build `{build}` (there is {known})");
    };
    let mut options: BTreeMap<String, Value> =
        ws.options.iter().map(|(name, o)| (name.clone(), o.default.clone())).collect();
    options.extend(chosen.options.clone());
    for (name, value) in overrides {
        options.insert(name.clone(), ws.option(name)?.read(name, value)?);
    }
    let platform = &ws.platforms[&chosen.platform];
    let profile = &ws.profiles[&chosen.profile];
    let toolchain = &platform.toolchain;
    let checked = Compiler::of(&ws.toolchains[toolchain].compiler).check_can_build(profile);
    checked.map_err(|e| in_file("robin.toml", &format!("build `{build}`: toolchain `{toolchain}`"), e))?;
    let active = Active {
        ws,
        build,
        platform: &chosen.platform,
        profile: &chosen.profile,
        options,
        toolchain: &platform.toolchain,
    };

    let from_presets = |uses| active.used(uses).map_err(|e| in_file("robin.toml", &format!("build `{build}`"), e));
    let (mut platform, mut profile) = (platform.clone(), profile.clone());
    for block in from_presets(&ws.platforms[&chosen.platform].use_)?.into_iter().rev() {
        let own = [&mut platform.flags, &mut platform.cxx_flags, &mut platform.c_flags];
        put_first(block, own, &mut platform.defines, &mut platform.link_flags);
    }
    for block in from_presets(&ws.profiles[&chosen.profile].use_)?.into_iter().rev() {
        let own = [&mut profile.flags, &mut profile.cxx_flags, &mut profile.c_flags];
        put_first(block, own, &mut profile.defines, &mut profile.link_flags);
    }
    let (platform, profile) = (&platform, &profile);

    let flags_for = |sanitized: bool| -> Result<PlatformFlags> {
        let of = |language| {
            let flags = active.expand_all(&common_flags(platform, profile, language, sanitized));
            Ok((language, flags.map_err(|e| in_file("robin.toml", &format!("build `{build}`"), e))?))
        };
        Language::ALL.into_iter().map(of).collect()
    };
    let own_flags = flags_for(true)?;
    // For fetched code and `std`.
    let mut platform_flags = flags_for(profile.sanitize_all)?;

    let mut libraries = Vec::new();
    for name in ordered(ws, &active)? {
        let flags = if ws.libraries[name].fetched { &platform_flags } else { &own_flags };
        libraries.push(active.library(name, flags)?);
    }
    active.check_items(&libraries)?;
    let mut commands = BTreeMap::new();
    for (name, command) in &ws.commands {
        let expanded = || -> Result<Command> {
            Ok(Command {
                run: active.expand_all(&command.run)?,
                inputs: active.expand_all(&command.inputs)?,
                outputs: command.outputs.clone(),
                depfile: command.depfile.clone(),
            })
        };
        commands.insert(name.clone(), expanded().map_err(|e| in_file("robin.toml", &format!("command `{name}`"), e))?);
    }
    let in_build = |e| in_file("robin.toml", &format!("build `{build}`"), e);
    let mut std_flags = platform_flags[&Language::Cxx].clone();
    std_flags.extend(active.expand_all(profile.speed.as_deref().unwrap_or_default()).map_err(in_build)?);
    take_included(&mut std_flags);
    let mut link_flags = active.expand_all(&platform.link_flags).map_err(in_build)?;
    // For the sanitizer's own library.
    link_flags.extend(sanitizers(profile));
    link_flags.extend(active.expand_all(&profile.link_flags).map_err(in_build)?);
    let std = match &ws.toolchains[&platform.toolchain].std {
        None => None,
        Some(std) => Some(Std {
            manifest: std.manifest.as_deref().map(|m| active.expand(m)).transpose()?,
            command: std.command.clone(),
            include_first: std.include_first.as_deref().map(|m| active.expand(m)).transpose()?,
            module_unit_defines: std.module_unit_defines.clone(),
            include_dirs: active.expand_all(&std.include_dirs)?,
        }),
    };
    let mut tests = BTreeMap::new();
    let has_program = |test: &Test| ws.libraries.get(&test.run).is_none_or(|l| active.has(&l.settings.only));
    for (name, test) in ws.tests.iter().filter(|(_, test)| active.has(&test.only) && has_program(test)) {
        // The programs and tools it names stay in, and `robin test` fills them in. Nothing else that is only known
        // during a build is of use to it.
        let is_program = |name: &str| {
            ws.tools.contains_key(name)
                || ws.libraries.get(name).is_some_and(|l| matches!(l.kind, Kind::Executable | Kind::Plugin))
        };
        let kept = |name: &str| is_program(name).then(|| format!("{{{name}}}"));
        let fill = |text: &String| {
            active.check_braces(text)?;
            let text = expand(text, |name| kept(name).or_else(|| active.expand(&format!("{{{name}}}")).ok()))?;
            let text = expand(&text, kept)?;
            for name in names(&text) {
                if let Some(library) = ws.libraries.get(&name).filter(|l| !active.has(&l.settings.only)) {
                    return Err(not_here(&name, build, &library.settings.only));
                }
            }
            Ok(text)
        };
        let expanded = || -> Result<Test> {
            Ok(Test {
                args: test.args.iter().map(fill).collect::<Result<_>>()?,
                env: test.env.iter().map(|(k, v)| Ok((k.clone(), fill(v)?))).collect::<Result<_>>()?,
                ..test.clone()
            })
        };
        tests.insert(name.clone(), expanded().map_err(|e| in_file(&test.file, &format!("test `{name}`"), e))?);
    }
    let mut products = BTreeMap::new();
    let mut elsewhere: BTreeMap<String, Vec<String>> = ws
        .libraries
        .iter()
        .filter(|(_, l)| !active.has(&l.settings.only))
        .map(|(name, l)| (name.clone(), l.settings.only.clone()))
        .collect();
    for (name, product) in &ws.products {
        let needs = product.needs(ws);
        if let Some(only) = needs.iter().find_map(|need| elsewhere.get(need)) {
            let only = only.clone();
            elsewhere.insert(name.clone(), only);
            continue;
        }
        if !active.has(&product.only) {
            elsewhere.insert(name.clone(), product.only.clone());
            continue;
        }
        // Only some of the workspace was loaded, and not for this one.
        if product.check_names(name, ws).is_err() {
            continue;
        }
        let fill = |text: &String| {
            active.check_braces(text)?;
            expand(text, |name| {
                if [OUT, JOBS].contains(&name) || ws.tools.contains_key(name) || needs.contains(name) {
                    return Some(format!("{{{name}}}"));
                }
                let value = active.expand(&format!("{{{name}}}")).ok()?;
                let is_option = ws.options.contains_key(name.strip_suffix(".index").unwrap_or(name));
                Some(if is_option { value } else { ws.root.join(value).display().to_string() })
            })
        };
        let expanded = || -> Result<Product> {
            Ok(Product {
                run: product.run.iter().map(fill).collect::<Result<_>>()?,
                env: product.env.iter().map(|(k, v)| Ok((k.clone(), fill(v)?))).collect::<Result<_>>()?,
                ..product.clone()
            })
        };
        let expanded = expanded().map_err(|e| in_file(&product.file, &format!("product `{name}`"), e))?;
        products.insert(name.clone(), expanded);
    }
    let resolved = Resolved {
        tests,
        products,
        build: build.into(),
        profile: chosen.profile.clone(),
        toolchain: platform.toolchain.clone(),
        compiler: ws.toolchains[&platform.toolchain].compiler.clone(),
        options: active.options.clone(),
        libraries,
        elsewhere,
        commands,
        std,
        std_flags,
        std_is_linked: false,
        link_flags,
        platform: chosen.platform.clone(),
        emulator: active.expand_all(&platform.emulator).map_err(in_build)?,
        platform_flags: platform_flags.remove(&Language::Cxx).expect("every language has some"),
    };
    resolved.check_variants()?;
    Ok(resolved)
}

/// Puts what a preset's `block` has before what a platform or a profile that uses it has itself.
fn put_first(block: &Settings, flags: [&mut Vec<String>; 3], defines: &mut Vec<String>, link_flags: &mut Vec<String>) {
    let [all, cxx, c] = flags;
    let lists = [
        (all, &block.flags),
        (cxx, &block.cxx_flags),
        (c, &block.c_flags),
        (defines, &block.defines),
        (link_flags, &block.link_flags),
    ];
    for (own, first) in lists {
        own.splice(0..0, first.iter().cloned());
    }
}

/// The flags that all sources of a language get, or all but fetched ones if `sanitized`.
fn common_flags(platform: &Platform, profile: &Profile, language: Language, sanitized: bool) -> Vec<String> {
    let mut flags = platform.flags.clone();
    flags.extend_from_slice(only(language, &platform.cxx_flags, &platform.c_flags));
    flags.extend(platform.defines.iter().map(|d| format!("-D{d}")));
    if sanitized {
        // Before the profile's own flags, which may take single checks out again.
        flags.extend(sanitizers(profile));
        flags.extend(profile.sanitize_ignore.iter().map(|file| format!("-fsanitize-ignorelist={file}")));
    }
    flags.extend(profile.flags.iter().cloned());
    flags.extend_from_slice(only(language, &profile.cxx_flags, &profile.c_flags));
    flags.extend(profile.defines.iter().map(|d| format!("-D{d}")));
    flags.extend(profile.lto.map(|lto| match lto {
        Lto::Thin => "-flto=thin".to_string(),
        Lto::Full => "-flto=full".to_string(),
    }));
    flags
}

/// Takes the files that are included before a source out of `flags`. Clang lets nothing come before a module, and none
/// of what it says changes with the files of those who import it.
fn take_included(flags: &mut Vec<String>) -> Vec<String> {
    let mut included = Vec::new();
    let mut kept = Vec::new();
    let mut rest = std::mem::take(flags).into_iter();
    while let Some(flag) = rest.next() {
        let value = if TAKES_VALUE.contains(&flag.as_str()) { rest.next() } else { None };
        let to = if includes_file(&flag) { &mut included } else { &mut kept };
        to.push(flag);
        to.extend(value);
    }
    *flags = kept;
    included
}

fn sanitizers(profile: &Profile) -> Option<String> {
    (!profile.sanitize.is_empty()).then(|| format!("-fsanitize={}", profile.sanitize.join(",")))
}

/// Those of the two lists that `language` gets.
fn only<'a>(language: Language, cxx: &'a [String], c: &'a [String]) -> &'a [String] {
    match language {
        Language::Cxx => cxx,
        Language::C => c,
        Language::Asm | Language::PreprocessedAsm => &[],
    }
}

type PlatformFlags = BTreeMap<Language, Vec<String>>;

fn not_here(name: &str, build: &str, only: &[String]) -> Error {
    Error(format!("`{name}` is not in the build `{build}`, only in {}", only.join(", ")))
}

fn in_file(file: &str, what: &str, e: Error) -> Error {
    Error(format!("{file}: {what}: {e}"))
}

/// An option that is a list, and one of its items.
type Item = (String, String);

/// The choices one build makes.
struct Active<'a> {
    ws: &'a Workspace,
    build: &'a str,
    platform: &'a str,
    profile: &'a str,
    options: BTreeMap<String, Value>,
    toolchain: &'a str,
}

impl<'a> Active<'a> {
    fn applies(&self, when: &When) -> bool {
        match when {
            When::Name(name) => [self.build, self.platform, self.profile].contains(&name.as_str()),
            When::Option { name, value } => self.ws.options[name].is(&self.options[name], value),
        }
    }

    /// Whether this build has a target or test with such an `only`.
    fn has(&self, only: &[String]) -> bool {
        self.ws.is_in(self.build, only)
    }

    /// `settings`, then each of its `when` blocks that applies.
    fn blocks(&self, settings: &'a Settings) -> impl Iterator<Item = &'a Settings> {
        let when = settings.when.iter().filter(|(when, _)| self.applies(when)).map(|(_, s)| s);
        std::iter::once(settings).chain(when)
    }

    /// The presets `settings` uses, each once and after the presets it uses itself.
    fn presets(&self, uses: &'a [String], found: &mut Vec<&'a str>, path: &mut Vec<&'a str>) -> Result<()> {
        for name in uses {
            if path.contains(&name.as_str()) {
                fail!("presets use each other: {} -> {name}", path.join(" -> "));
            }
            if found.contains(&name.as_str()) {
                continue;
            }
            path.push(name);
            self.presets(&self.ws.presets[name].use_, found, path)?;
            path.pop();
            found.push(name);
        }
        Ok(())
    }

    fn library(&self, name: &str, platform_flags: &PlatformFlags) -> Result<Library> {
        let library = &self.ws.libraries[name];
        self.units(name, platform_flags).map_err(|e| in_file(&library.file, &format!("{} `{name}`", library.kind), e))
    }

    fn units(&self, name: &str, platform_flags: &PlatformFlags) -> Result<Library> {
        let library = &self.ws.libraries[name];
        let blocks = self.target_blocks(name)?;
        let intent = blocks.iter().filter_map(|b| b.optimize).next_back();
        // A variant's come after its original's.
        let from_original = match &library.settings.variant_of {
            Some(original) => self.all_blocks(&self.ws.libraries[original].settings)?.len(),
            None => blocks.len(),
        };
        let flags = |blocks: &[&Settings], language| -> Vec<String> {
            blocks
                .iter()
                .flat_map(|b| b.flags.iter().chain(only(language, &b.cxx_flags, &b.c_flags)))
                .cloned()
                .collect()
        };

        let mut local = Local::default();
        for block in &blocks {
            local.add(&block.defines, &block.include_dirs, &block.system_include_dirs);
        }
        for public in self.public(name)? {
            local.add(&public.defines, &public.include_dirs, &public.system_include_dirs);
        }

        let excluded: BTreeSet<&String> = blocks.iter().flat_map(|b| b.left_out()).collect();
        if !excluded.is_empty() && blocks.iter().flat_map(|b| &b.sources).all(|source| excluded.contains(source)) {
            fail!("exclude: in build `{}`, that takes all of its sources away", self.build);
        }
        let mut sources = Vec::new();
        for source in blocks.iter().flat_map(|b| &b.sources).filter(|source| !excluded.contains(source)) {
            if !sources.contains(source) {
                sources.push(source.clone());
            }
        }
        let mut files = Vec::new();
        for (pattern, file) in blocks.iter().flat_map(|b| &b.files) {
            files.push((self.globs(pattern)?.into_iter().map(|(_, glob)| glob).collect::<Vec<_>>(), file));
        }
        let mut units = Vec::new();
        for source in sources {
            let mut intent = intent;
            let mut special = false;
            let (mut file_flags, mut file_defines) = (Vec::new(), Vec::new());
            for (globs, file) in &files {
                if globs.iter().any(|glob| glob.is_match(&source)) {
                    special = true;
                    intent = file.optimize.or(intent);
                    file_flags.extend(file.flags.iter().cloned());
                    file_defines.extend(file.defines.iter().cloned());
                }
            }
            // One of no known kind is refused later, once it is clear that it is wanted.
            let language = Language::of(&source).unwrap_or_default();
            let mut context = platform_flags[&language].clone();
            context.extend(self.expand_all(self.intent(intent)?)?);
            let (original, variant) = blocks.split_at(from_original);
            context.extend(self.expand_all(&flags(original, language))?);
            let mut file_flags = self.expand_all(&file_flags)?;
            let mut local_flags = take_included(&mut context);
            // The sources of a variant import its own modules, which need the variant's files as well.
            if variant.is_empty() {
                local_flags.extend(take_included(&mut file_flags));
            }
            context.extend(self.expand_all(&flags(variant, language))?);
            context.extend(file_flags);
            let mut own = local.clone();
            own.add(&file_defines, &[], &[]);
            local_flags.extend(self.expand_all(&own.flags())?);
            units.push(Unit {
                library: name.into(),
                source: self.expand(&source)?,
                language,
                context_flags: context,
                local_flags,
                special,
                broken: false,
            });
        }
        let mut visible: BTreeSet<String> =
            self.dependencies(name)?.into_iter().map(|(dep, _)| dep.to_string()).collect();
        let links = self.links(name)?;
        let original = |library: &str| self.ws.libraries[library].settings.variant_of.as_ref();
        let listed: BTreeSet<&str> = visible.iter().map(|l| l.as_str()).chain(links.iter().copied()).collect();
        if let Some((variant, original)) = listed
            .iter()
            .filter_map(|l| Some((l, original(l)?)))
            .find(|(_, original)| listed.contains(original.as_str()))
        {
            fail!("it lists both `{original}` and its variant `{variant}`");
        }
        let deps = listed.into_iter().map(String::from).collect();
        // The interfaces of a variant are its original's.
        let originals: Vec<&String> = visible.iter().map(|l| l.as_str()).chain([name]).filter_map(original).collect();
        visible.extend(originals.into_iter().cloned());
        let list = |pick: fn(&Settings) -> &Vec<String>| -> Result<Vec<String>> {
            self.expand_all(&blocks.iter().flat_map(|b| pick(b)).cloned().collect::<Vec<_>>())
        };
        let last = |pick: fn(&Settings) -> &Option<String>| -> Result<Option<String>> {
            blocks.iter().filter_map(|b| pick(b).as_ref()).next_back().map(|text| self.expand(text)).transpose()
        };
        let cargo = match library.kind {
            Kind::Cargo => Some(Cargo {
                dir: library.dir.clone(),
                package: last(|b| &b.package)?.unwrap_or(name.into()),
                profile: last(|b| &b.profile)?.unwrap_or("release".into()),
                features: list(|b| &b.features)?,
                target: last(|b| &b.target)?,
            }),
            _ => None,
        };
        Ok(Library {
            cargo,
            output: library.output(name),
            name: name.into(),
            kind: library.kind,
            units,
            deps,
            visible,
            file: library.file.clone(),
            declared: library.declared.clone(),
            links: links.into_iter().map(String::from).collect(),
            whole: blocks.iter().flat_map(|b| &b.link_whole).cloned().collect(),
            variant_of: library.settings.variant_of.clone(),
            include_dirs: [
                list(|b| &b.include_dirs)?,
                list(|b| &b.system_include_dirs)?,
                list(|b| &b.public.include_dirs)?,
                list(|b| &b.public.system_include_dirs)?,
            ]
            .concat(),
            link_flags: list(|b| &b.link_flags)?,
            system_libs: list(|b| &b.system_libs)?,
            unity: blocks.iter().filter_map(|b| b.unity).next_back().filter(|n| *n > 1),
            broken: false,
        })
    }

    /// What a target's robin.toml says. A variant has all that its original has, and then its own.
    fn target_blocks(&self, name: &str) -> Result<Vec<&'a Settings>> {
        let settings = &self.ws.libraries[name].settings;
        let mut blocks = match &settings.variant_of {
            Some(original) => self.all_blocks(&self.ws.libraries[original].settings)?,
            None => vec![],
        };
        blocks.extend(self.all_blocks(settings)?);
        Ok(blocks)
    }

    fn all_blocks(&self, settings: &'a Settings) -> Result<Vec<&'a Settings>> {
        let mut blocks = self.used(&settings.use_)?;
        blocks.extend(self.blocks(settings));
        Ok(blocks)
    }

    /// What the presets `uses` say, and those that they use themselves.
    fn used(&self, uses: &'a [String]) -> Result<Vec<&'a Settings>> {
        let mut presets = Vec::new();
        self.presets(uses, &mut presets, &mut Vec::new())?;
        Ok(presets.into_iter().flat_map(|p| self.blocks(&self.ws.presets[p])).collect())
    }

    /// The flags to optimise with: for speed, unless `chosen` says otherwise.
    fn intent(&self, chosen: Option<Intent>) -> Result<&'a [String]> {
        let profile = &self.ws.profiles[self.profile];
        let (name, flags) = match chosen.unwrap_or(Intent::Speed) {
            Intent::Speed => ("speed", &profile.speed),
            Intent::Size => ("size", &profile.size),
            Intent::Debug => ("debug", &profile.debug),
        };
        let optimises = [&profile.speed, &profile.size, &profile.debug].iter().any(|flags| flags.is_some());
        if flags.is_none() && optimises {
            let who = if chosen.is_some() { "this asks for" } else { "all that do not choose get" };
            let profile = self.profile;
            fail!("the profile `{profile}` has no `{name}`, which {who}; give it one, which may be empty");
        }
        Ok(flags.as_deref().unwrap_or_default())
    }

    /// The libraries `name` lists, and whether each is passed on to its own dependents.
    fn dependencies(&self, name: &str) -> Result<Vec<(&'a str, bool)>> {
        let mut found: Vec<(&str, bool)> = Vec::new();
        for block in self.target_blocks(name)? {
            let private = block.private_deps.iter().chain(&block.compile_deps).map(|d| (d.as_str(), false));
            for (dep, passed_on) in block.deps.iter().map(|d| (d.as_str(), true)).chain(private) {
                match found.iter_mut().find(|(d, _)| *d == dep) {
                    Some(known) => known.1 |= passed_on,
                    None => found.push((dep, passed_on)),
                }
            }
        }
        Ok(found)
    }

    /// The libraries `name` lists that must be linked where it is.
    fn links(&self, name: &str) -> Result<Vec<&'a str>> {
        let mut found: Vec<&str> = Vec::new();
        for block in self.target_blocks(name)? {
            for dep in block.deps.iter().chain(&block.private_deps).chain(&block.link_deps).chain(&block.link_whole) {
                if !found.contains(&dep.as_str()) {
                    found.push(dep);
                }
            }
        }
        Ok(found)
    }

    /// The public settings `name` compiles with: its own, then those of every library it can see.
    fn public(&self, name: &str) -> Result<Vec<&'a Public>> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::from([name.to_string()]);
        let mut pending = vec![name.to_string()];
        while let Some(library) = pending.pop() {
            for block in self.target_blocks(&library)? {
                found.push(&block.public);
            }
            for (dep, passed_on) in self.dependencies(&library)?.into_iter().rev() {
                if (passed_on || library == name) && seen.insert(dep.to_string()) {
                    pending.push(dep.to_string());
                }
            }
        }
        Ok(found)
    }

    /// What a pattern of `files` stands for: one for each item of an option that is a list, with those options and items.
    fn globs(&self, pattern: &str) -> Result<Vec<(Vec<Item>, GlobMatcher)>> {
        let mut patterns = vec![(vec![], pattern.to_string())];
        for (name, braces) in lists(&self.ws.options, pattern) {
            let Value::List(items) = &self.options[name] else { continue };
            let filled = patterns.iter().flat_map(|(from, pattern)| {
                items.iter().map(|item| {
                    let from = from.iter().cloned().chain([(name.clone(), item.clone())]).collect();
                    (from, pattern.replace(&braces, &literal(&item.replace('\\', "/"))))
                })
            });
            patterns = filled.collect();
        }
        let mut globs = Vec::new();
        for (from, filled) in patterns {
            let Some(path) = files::join("", &filled) else {
                fail!("files.\"{pattern}\": `{filled}` is outside the workspace");
            };
            globs.push((from, glob(&path)?));
        }
        Ok(globs)
    }

    /// Fails if some item of an option that is a list chooses none of the sources. Several targets can share the
    /// option, and then it is enough that one has some.
    fn check_items(&self, libraries: &[Library]) -> Result<()> {
        let mut unused: BTreeMap<Item, &str> = BTreeMap::new();
        let mut used = BTreeSet::new();
        for library in libraries {
            let blocks = self.target_blocks(&library.name)?;
            let has_list = |pattern: &&String| lists(&self.ws.options, pattern).next().is_some();
            for pattern in blocks.iter().flat_map(|b| b.files.keys()).filter(has_list) {
                for (from, glob) in self.globs(pattern)? {
                    let matches = !from.is_empty() && library.units.iter().any(|unit| glob.is_match(&unit.source));
                    for item in from {
                        if matches {
                            used.insert(item);
                        } else {
                            unused.entry(item).or_insert(&library.name);
                        }
                    }
                }
            }
        }
        match unused.iter().find(|(item, _)| !used.contains(*item)) {
            None => Ok(()),
            Some(((option, item), name)) => {
                let library = &self.ws.libraries[*name];
                let what = format!("{} `{name}`", library.kind);
                let why = format!("option `{option}`: `{item}` matches none of the sources that `files` is about");
                Err(in_file(&library.file, &what, Error(why)))
            }
        }
    }

    /// Fails if `text` has an option in braces that cannot be there.
    fn check_braces(&self, text: &str) -> Result<()> {
        if let Some((name, braces)) = lists(&self.ws.options, text).next() {
            fail!("`{text}`: option `{name}` is a list, so `{braces}` can only be in a pattern of `files`");
        }
        for (name, option) in self.ws.options.iter().filter(|(_, o)| o.values.is_none()) {
            if text.contains(&format!("{{{name}.index}}")) {
                option.values(name).map_err(|e| Error(format!("`{text}`: {e}")))?;
            }
        }
        Ok(())
    }

    fn expand_all(&self, texts: &[String]) -> Result<Vec<String>> {
        texts.iter().map(|t| self.expand(t)).collect()
    }

    /// Fills in `{option}`, `{option.index}` and the toolchain's folders. Braces around anything that is not a plain
    /// name are left alone.
    fn expand(&self, text: &str) -> Result<String> {
        if text.contains('{') {
            self.check_braces(text)?;
        }
        expand(text, |name| {
            if let Some(value) = self.options.get(name) {
                return Some(value.to_string());
            }
            if let Some(option) = name.strip_suffix(".index") {
                let (now, option) = (self.options.get(option)?, &self.ws.options[option]);
                return Some(option.values.as_ref()?.iter().position(|v| option.is(now, v))?.to_string());
            }
            if name == "root" || self.ws.toolchains[self.toolchain].links.contains_key(name) {
                return Some(link(self.toolchain, name));
            }
            if self.ws.fetches.contains(name) {
                return Some(layout::fetch(name));
            }
            let later =
                self.ws.commands.contains_key(name) || self.ws.tools.contains_key(name) || BUILT_IN.contains(&name);
            later.then(|| format!("{{{name}}}"))
        })
    }
}

/// Where the workspace reaches folder `name` of a toolchain, the same in every checkout.
pub fn link(toolchain: &str, name: &str) -> String {
    format!("{}/{toolchain}/{name}", layout::TOOLCHAINS)
}

/// Replaces each `{name}` in `text` with what `value` gives for it.
pub fn expand(text: &str, value: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let end = rest.find('}').unwrap_or(0);
        let name = rest.get(1..end).unwrap_or("");
        let plain = name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
        if plain {
            match value(name) {
                Some(v) => out.push_str(&v),
                None => fail!("`{text}`: nothing is called `{{{name}}}`"),
            }
            rest = &rest[end + 1..];
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The names of `text`'s placeholders.
pub fn names(text: &str) -> Vec<String> {
    let found = std::cell::RefCell::new(Vec::new());
    let _ = expand(text, |name| {
        found.borrow_mut().push(name.to_string());
        Some(String::new())
    });
    found.into_inner()
}

#[derive(Default, Clone)]
struct Local {
    defines: Vec<String>,
    include_dirs: Vec<String>,
    system_include_dirs: Vec<String>,
}

impl Local {
    fn add(&mut self, defines: &[String], include_dirs: &[String], system_include_dirs: &[String]) {
        for (list, more) in [
            (&mut self.defines, defines),
            (&mut self.include_dirs, include_dirs),
            (&mut self.system_include_dirs, system_include_dirs),
        ] {
            for item in more {
                if !list.contains(item) {
                    list.push(item.clone());
                }
            }
        }
    }

    fn flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = self.defines.iter().map(|d| format!("-D{d}")).collect();
        flags.extend(self.include_dirs.iter().map(|d| format!("-I{d}")));
        flags.extend(self.system_include_dirs.iter().flat_map(|d| ["-isystem".to_string(), d.clone()]));
        flags
    }
}

/// A pattern that matches `text` alone.
fn literal(text: &str) -> String {
    text.chars().map(|c| if "*?[]{}".contains(c) { format!("[{c}]") } else { c.into() }).collect()
}

/// Every library, dependencies first.
fn ordered<'a>(ws: &'a Workspace, active: &Active<'a>) -> Result<Vec<&'a str>> {
    fn visit<'a>(active: &Active<'a>, name: &'a str, done: &mut Vec<&'a str>, path: &mut Vec<&'a str>) -> Result<()> {
        if done.contains(&name) {
            return Ok(());
        }
        if let Some(at) = path.iter().position(|p| *p == name) {
            fail!("libraries depend on each other: {} -> {name}", path[at..].join(" -> "));
        }
        let library = &active.ws.libraries[name];
        if !active.has(&library.settings.only) {
            let user = &active.ws.libraries[*path.last().expect("one that is asked for is there")];
            let what = format!("{} `{}`", user.kind, path[path.len() - 1]);
            return Err(in_file(&user.file, &what, not_here(name, active.build, &library.settings.only)));
        }
        path.push(name);
        if let Some(original) = &library.settings.variant_of {
            visit(active, original, done, path)?;
        }
        let compiled = active.dependencies(name)?.into_iter().map(|(dep, _)| dep);
        for dep in compiled.chain(active.links(name)?) {
            visit(active, dep, done, path)?;
        }
        path.pop();
        done.push(name);
        Ok(())
    }
    let mut done = Vec::new();
    for (name, _) in ws.libraries.iter().filter(|(_, l)| active.has(&l.settings.only)) {
        visit(active, name, &mut done, &mut Vec::new())?;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::load;

    const ROOT: &str = r#"
[toolchain.t]
root = "/usr"
links = { runtimes = "rt" }
[platform.device]
toolchain = "t"
flags = ["-platform", "--sysroot={runtimes}"]
defines = ["PLATFORM"]
[profile.release]
flags = ["-profile"]
speed = ["-O2"]
size = ["-Oz"]
lto = "thin"
[profile.debug]
speed = ["-Og"]
[option.log_floor]
values = ["trace", "debug", "info", "warn", "error", "off"]
default = "debug"
[build.fw]
platform = "device"
profile = "release"
options = { log_floor = "off" }
[build.dev]
platform = "device"
profile = "debug"
[preset.first]
flags = ["-first"]
when.device.flags = ["-first-device"]
[preset.second]
use = ["first"]
flags = ["-second"]
"#;

    fn build(libraries: &str, name: &str) -> Result<Resolved> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("robin.toml"), format!("{ROOT}{libraries}")).unwrap();
        for f in ["a.cpp", "b.cpp", "c.cpp"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        for folder in ["inc", "sys"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        resolve(&load(dir.path())?, name, &BTreeMap::new())
    }

    fn unit(r: &Resolved, source: &str) -> Unit {
        r.libraries.iter().flat_map(|l| &l.units).find(|u| u.source == source).unwrap().clone()
    }

    #[test]
    fn flags_come_in_the_documented_order() {
        let r = build(
            "[library.a]\nuse = [\"second\"]\nsources = [\"a.cpp\"]\nflags = [\"-target\"]\nfiles.\"a.cpp\".flags = [\"-file\"]\n",
            "fw",
        );
        let expected = [
            "-platform",
            "--sysroot=.robin/tc/t/runtimes",
            "-DPLATFORM",
            "-profile",
            "-flto=thin",
            "-O2",
            "-first",
            "-first-device",
            "-second",
            "-target",
            "-file",
        ];
        assert_eq!(unit(&r.unwrap(), "a.cpp").context_flags, expected);
    }

    // Elsewhere it is refused.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_of_a_gcc_build_cannot_ask_for_clang() {
        let text = "[toolchain.g]\nroot = \"/usr\"\ncompiler = \"g++\"\n[platform.gcc]\ntoolchain = \"g\"\n\
            [build.gnu]\nplatform = \"gcc\"\nprofile = \"debug\"\n\
            [command.old]\nrun = [\"{clang}\", \"-E\"]\noutputs = [\"o\"]\n\
            [command.new]\nrun = [\"{cxx}\", \"-E\"]\noutputs = [\"o\"]\n";
        // Only a command that runs matters, as other builds may need the rest.
        let gnu = build(text, "gnu").unwrap();
        gnu.check_command("new").unwrap();
        let said = gnu.check_command("old").unwrap_err().to_string();
        assert!(said.contains("`{clang}`") && said.contains("`{cxx}`") && said.contains("toolchain `g`"), "{said}");
        let clang = build(text, "dev").unwrap();
        clang.check_command("old").unwrap();
        clang.check_command("new").unwrap();
    }

    #[test]
    fn when_applies_only_to_the_active_name() {
        let text = "[library.a]\nsources = [\"a.cpp\"]\nwhen.release.sources = [\"b.cpp\"]\nwhen.dev.defines = [\"DEV\"]\nwhen.log_floor.off.defines = [\"QUIET\"]\n";
        let fw = build(text, "fw").unwrap();
        assert_eq!(fw.libraries[0].units.len(), 2);
        assert_eq!(unit(&fw, "a.cpp").local_flags, ["-DQUIET"]);
        let dev = build(text, "dev").unwrap();
        assert_eq!(dev.libraries[0].units.len(), 1);
        assert_eq!(unit(&dev, "a.cpp").local_flags, ["-DDEV"]);
    }

    #[test]
    fn option_value_and_index_reach_defines() {
        let text =
            "[library.a]\nsources = [\"a.cpp\"]\ndefines = [\"F={log_floor.index}\", \"N={log_floor}\", \"X={1,2}\"]\n";
        assert_eq!(unit(&build(text, "fw").unwrap(), "a.cpp").local_flags, ["-DF=5", "-DN=off", "-DX={1,2}"]);
        assert_eq!(unit(&build(text, "dev").unwrap(), "a.cpp").local_flags, ["-DF=1", "-DN=debug", "-DX={1,2}"]);
    }

    const FREE: &str = "[option.only]\ndefault = \"\"\n[option.dirs]\ndefault = [\"one\", \"two\"]\n\
        [build.chosen]\nplatform = \"device\"\nprofile = \"debug\"\noptions = { only = \"x y\", dirs = [] }\n";

    /// Resolves target `a`, which has a source in each of three folders, and other files beside it.
    fn free(target: &str, build: &str, options: &[(&str, &str)]) -> Result<Resolved> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("robin.toml"), format!("{ROOT}{FREE}")).unwrap();
        for f in ["src/one/a.cpp", "src/two/b.cpp", "src/three/c.cpp", "src/other/d.cpp"] {
            std::fs::create_dir_all(dir.path().join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let sources = "sources = [\"one/*.cpp\", \"two/*.cpp\", \"three/*.cpp\"]";
        std::fs::write(dir.path().join("src/robin.toml"), format!("[library.a]\n{sources}\n{target}\n")).unwrap();
        let options = options.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        resolve(&load(dir.path())?, build, &options)
    }

    #[test]
    fn a_text_option_takes_any_text() {
        let target = "defines = [\"ONLY={only}\"]\nwhen.only.set.defines = [\"SOME\"]";
        let flags = |build, options: &[_]| unit(&free(target, build, options).unwrap(), "src/one/a.cpp").local_flags;
        assert_eq!(flags("dev", &[]), ["-DONLY="]);
        assert_eq!(flags("chosen", &[]), ["-DONLY=x y", "-DSOME"]);
        assert_eq!(flags("dev", &[("only", "a;b=c")]), ["-DONLY=a;b=c", "-DSOME"]);
        assert_eq!(flags("chosen", &[("only", "")]), ["-DONLY="]);
        for wrong in ["{out}", "a}"] {
            let said = free(target, "dev", &[("only", wrong)]).unwrap_err().to_string();
            assert!(said.contains("option `only`") && said.contains("braces"), "{said}");
        }
        let said = free("defines = [\"N={only.index}\"]", "dev", &[]).unwrap_err().to_string();
        assert!(said.contains("library `a`") && said.contains("`only` has no list of `values`"), "{said}");
    }

    #[test]
    fn a_list_option_chooses_files() {
        let target = "files.\"{dirs}/**/*.cpp\".flags = [\"-checked\"]\nwhen.dirs.set.defines = [\"CHECKS\"]";
        let checked = |build, options: &[_]| {
            let resolved = free(target, build, options).unwrap();
            let units = &resolved.libraries[0].units;
            let on = units.iter().filter(|u| u.context_flags.contains(&"-checked".to_string()));
            assert_eq!(units[0].local_flags.is_empty(), on.clone().count() == 0);
            on.map(|u| u.source.clone()).collect::<Vec<_>>()
        };
        assert_eq!(checked("dev", &[]), ["src/one/a.cpp", "src/two/b.cpp"]);
        assert_eq!(checked("chosen", &[]), Vec::<String>::new());
        assert_eq!(checked("chosen", &[("dirs", "three/;one")]), ["src/one/a.cpp", "src/three/c.cpp"]);
        assert_eq!(checked("dev", &[("dirs", "./three,two")]), ["src/two/b.cpp", "src/three/c.cpp"]);
        assert_eq!(checked("dev", &[("dirs", "")]), Vec::<String>::new());
        // One is not there, and the other has no source of the target.
        for wrong in ["tow", "other"] {
            let said = free(target, "dev", &[("dirs", &format!("one;{wrong}"))]).unwrap_err().to_string();
            assert!(said.contains(&format!("option `dirs`: `{wrong}`")) && said.contains("library `a`"), "{said}");
        }
        // Several targets can share it.
        let shared = format!("{target}\n[library.b]\nsources = [\"other/*.cpp\"]\n{target}");
        let resolved = free(&shared, "dev", &[("dirs", "one;other")]).unwrap();
        assert!(unit(&resolved, "src/other/d.cpp").context_flags.contains(&"-checked".to_string()));
        let said = free(target, "dev", &[("dirs", "../..")]).unwrap_err().to_string();
        assert!(said.contains("outside the workspace"), "{said}");
    }

    #[test]
    fn an_item_of_a_list_option_is_no_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let target = "[library.a]\nsources = [\"**/*.cpp\"]\nfiles.\"{dirs}/*.cpp\".flags = [\"-checked\"]\n";
        let root = format!("{ROOT}[option.dirs]\ndefault = []\n{target}");
        std::fs::write(dir.path().join("robin.toml"), root).unwrap();
        for f in ["br[1]/a.cpp", "br1/b.cpp"] {
            std::fs::create_dir(dir.path().join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let ws = load(dir.path()).unwrap();
        let resolved = |items: &str| resolve(&ws, "dev", &[("dirs".to_string(), items.to_string())].into());
        let units = resolved("br[1]").unwrap().libraries.remove(0).units;
        let on = units.iter().filter(|u| u.context_flags.contains(&"-checked".to_string()));
        assert_eq!(on.map(|u| u.source.as_str()).collect::<Vec<_>>(), ["br[1]/a.cpp"]);
        assert!(resolved("br*").unwrap_err().to_string().contains("`br*`"));
    }

    #[test]
    fn a_preset_can_use_a_list_option_for_some_builds() {
        let dir = tempfile::tempdir().unwrap();
        let checks = "[preset.checks]\nwhen.log_floor.off.files.\"{dirs}/*.cpp\".flags = [\"-checked\"]\n";
        let target = "[library.a]\nuse = [\"checks\"]\nsources = [\"one/a.cpp\", \"b.cpp\"]\n";
        let options = "[option.dirs]\ndefault = [\"one\"]\n";
        std::fs::write(dir.path().join("robin.toml"), format!("{ROOT}{options}{checks}{target}")).unwrap();
        std::fs::create_dir(dir.path().join("one")).unwrap();
        for f in ["one/a.cpp", "b.cpp"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let ws = load(dir.path()).unwrap();
        for (build, wanted) in [("fw", vec!["one/a.cpp"]), ("dev", vec![])] {
            let resolved = resolve(&ws, build, &BTreeMap::new()).unwrap();
            let units = resolved.libraries[0].units.iter();
            let checked = units.filter(|u| u.context_flags.contains(&"-checked".to_string()));
            assert_eq!(checked.map(|u| u.source.as_str()).collect::<Vec<_>>(), wanted);
        }
    }

    #[test]
    fn a_list_option_is_for_files_alone() {
        for setting in ["defines", "flags", "include_dirs", "link_flags"] {
            let said = free(&format!("{setting} = [\"-x{{dirs}}\"]"), "dev", &[]).unwrap_err().to_string();
            assert!(said.contains("library `a`") && said.contains("option `dirs` is a list"), "{said}");
        }
    }

    #[test]
    fn unknown_placeholder_is_an_error() {
        let e = build("[library.a]\nsources = [\"a.cpp\"]\ndefines = [\"F={flor}\"]\n", "fw").unwrap_err().to_string();
        assert!(e.contains("{flor}") && e.contains("library `a`"), "{e}");
    }

    #[test]
    fn overrides_win_and_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{ROOT}[library.a]\nsources = [\"a.cpp\"]\ndefines = [\"N={{log_floor}}\"]\n");
        std::fs::write(dir.path().join("robin.toml"), text).unwrap();
        std::fs::write(dir.path().join("a.cpp"), "").unwrap();
        let ws = load(dir.path()).unwrap();
        let with = |k: &str, v: &str| resolve(&ws, "fw", &BTreeMap::from([(k.to_string(), v.to_string())]));
        assert_eq!(unit(&with("log_floor", "info").unwrap(), "a.cpp").local_flags, ["-DN=info"]);
        assert!(with("log_floor", "loud").unwrap_err().to_string().contains("loud"));
        assert!(with("lgo_floor", "info").unwrap_err().to_string().contains("lgo_floor"));
        assert!(resolve(&ws, "nope", &BTreeMap::new()).unwrap_err().to_string().contains("nope"));
    }

    const CHAIN: &str = "[library.a]\nsources = [\"a.cpp\"]\ndefines = [\"A_PRIVATE\"]\nflags = [\"-a\"]\npublic = { defines = [\"A\"], include_dirs = [\"inc\"], system_include_dirs = [\"sys\"] }\n";

    #[test]
    fn public_settings_pass_through_deps_only() {
        let through = |kind: &str| {
            let text = format!(
                "{CHAIN}[library.b]\nsources = [\"b.cpp\"]\n{kind} = [\"a\"]\n[library.c]\nsources = [\"c.cpp\"]\ndeps = [\"b\"]\n"
            );
            let r = build(&text, "fw").unwrap();
            (unit(&r, "b.cpp").local_flags, unit(&r, "c.cpp").local_flags)
        };
        let public = ["-DA", "-Iinc", "-isystem", "sys"];
        assert_eq!(through("deps"), (public.map(String::from).to_vec(), public.map(String::from).to_vec()));
        assert_eq!(through("private_deps"), (public.map(String::from).to_vec(), vec![]));
        assert_eq!(through("compile_deps"), (public.map(String::from).to_vec(), vec![]));
    }

    #[test]
    fn library_flags_stay_private() {
        let r = build(&format!("{CHAIN}[library.b]\nsources = [\"b.cpp\"]\ndeps = [\"a\"]\n"), "fw").unwrap();
        assert!(unit(&r, "a.cpp").context_flags.contains(&"-a".to_string()));
        assert!(!unit(&r, "b.cpp").context_flags.contains(&"-a".to_string()));
        assert_eq!(unit(&r, "a.cpp").local_flags, ["-DA_PRIVATE", "-DA", "-Iinc", "-isystem", "sys"]);
        assert_eq!(r.libraries[1].visible, BTreeSet::from(["a".to_string()]));
    }

    #[test]
    fn file_override_replaces_the_intent() {
        let text = "[library.a]\nsources = [\"a.cpp\", \"b.cpp\"]\noptimize = \"size\"\nfiles.\"b.cpp\".optimize = \"speed\"\n";
        let r = build(text, "fw").unwrap();
        let level = |f: &str| {
            unit(&r, f).context_flags.iter().filter(|f| f.starts_with("-O")).cloned().collect::<Vec<_>>().join(" ")
        };
        assert_eq!((level("a.cpp").as_str(), level("b.cpp").as_str()), ("-Oz", "-O2"));
    }

    #[test]
    fn libraries_come_after_their_dependencies() {
        let text = "[library.a]\nsources = [\"a.cpp\"]\ndeps = [\"b\"]\n[library.b]\nsources = [\"b.cpp\"]\nprivate_deps = [\"c\"]\n[library.c]\nsources = [\"c.cpp\"]\n";
        let r = build(text, "fw").unwrap();
        assert_eq!(r.libraries.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
    }

    #[test]
    fn dependency_cycle_lists_its_members() {
        let text = "[library.a]\nsources = [\"a.cpp\"]\ndeps = [\"b\"]\n[library.b]\nsources = [\"b.cpp\"]\nprivate_deps = [\"c\"]\n[library.c]\nsources = [\"c.cpp\"]\ndeps = [\"b\"]\n";
        let e = build(text, "fw").unwrap_err().to_string();
        assert!(e.contains("b -> c -> b"), "{e}");
    }

    #[test]
    fn presets_come_before_what_their_profile_says() {
        let extra = r#"
[preset.base]
flags = ["-base"]
[preset.app]
use = ["base"]
flags = ["-app"]
cxx_flags = ["-app-cxx"]
defines = ["APP"]
link_flags = ["-app-link"]
[preset.app.when.log_floor.trace]
flags = ["-tracing"]
[preset.board]
defines = ["BOARD"]
[platform.other]
toolchain = "t"
use = ["board"]
flags = ["-other"]
[profile.app]
use = ["app"]
flags = ["-own"]
link_flags = ["-own-link"]
[build.both]
platform = "other"
profile = "app"
"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("robin.toml"), format!("{ROOT}{extra}")).unwrap();
        let ws = load(dir.path()).unwrap();
        let flags = |options: &BTreeMap<String, String>| resolve(&ws, "both", options).unwrap();
        let app = flags(&BTreeMap::new());
        assert_eq!(app.platform_flags, ["-other", "-DBOARD", "-base", "-app", "-own", "-app-cxx", "-DAPP"]);
        assert_eq!(app.link_flags, ["-app-link", "-own-link"]);
        let traced = flags(&BTreeMap::from([("log_floor".to_string(), "trace".to_string())]));
        assert!(traced.platform_flags.contains(&"-tracing".to_string()), "{:?}", traced.platform_flags);
    }
}
