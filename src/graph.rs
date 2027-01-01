//! Decides which compiles a build needs: every module, once for each set of flags its importers use.
use crate::files::Hash;
use crate::flags::context_flags;
use crate::manifest::Kind;
use crate::resolve::{Language, Library, Resolved, Unit};
use crate::scan::Scan;
use crate::{Result, fail};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// Where `import std` comes from, once found.
#[derive(Debug, Default)]
pub struct StdModules {
    /// Each module's name, and its source with the flags only it gets.
    pub modules: Vec<(String, Unit)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A source with its own library's flags, giving its object, and its BMI if it is an interface.
    Compile { bmi: bool },
    /// Only the BMI, with an importer's flags.
    Bmi,
    /// A library's objects in one file.
    Archive,
    /// A library that Cargo builds.
    Cargo,
    /// An executable or a plugin: its own objects, then its libraries, then the objects of `std`.
    Link,
    /// A list of the same for another linker.
    List,
}

#[derive(Debug)]
pub struct Node {
    pub action: Action,
    /// The source, or the target for an archive or a link.
    pub subject: String,
    pub library: String,
    pub language: Language,
    /// Everything but the toolchain's own flags, the BMIs and the outputs.
    pub flags: Vec<String>,
    /// How many of `flags` are the context's; the rest are the source's own.
    pub context_len: usize,
    pub context: Hash,
    pub scan: Option<Scan>,
    /// Nodes whose outputs this one uses. They all come earlier.
    pub deps: Vec<usize>,
    /// Whether it cannot be done for a reason that is known already.
    pub broken: bool,
}

/// One scan the plan needs: a source with a context's flags.
pub struct Wanted<'a> {
    pub unit: &'a Unit,
    pub context_flags: &'a [String],
}

pub type ScanAll<'s> = dyn FnMut(&[Wanted]) -> Result<Vec<Scan>> + 's;

pub fn context(toolchain: Hash, flags: &[String]) -> Hash {
    let toolchain = toolchain.to_string();
    let mut parts = vec![toolchain.as_bytes()];
    parts.extend(flags.iter().map(|f| f.as_bytes()));
    Hash::of(&parts)
}

/// What planning needs of whoever asks for it.
pub struct Asks<'a> {
    /// How messages name the source that imports a module.
    pub importer: &'a dyn Fn(&str, &str) -> String,
    /// If there is one, imports that cannot be found are added to it and left out. It has those of the scans too.
    pub problems: Option<&'a Mutex<Vec<String>>>,
    /// Gets the imports of modules whose library is not listed, in any case.
    pub missing: &'a Mutex<BTreeSet<Missing>>,
}

/// An import of a module whose library the importer's target does not list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Missing {
    /// The target that does not list it.
    pub target: String,
    /// The library that has the module.
    pub provider: String,
    /// The same in words.
    pub text: String,
}

/// Why an import cannot be had.
enum Trouble {
    Missing(Missing),
    Other(crate::Error),
}

/// The nodes that build `wanted`'s libraries, each after those it depends on.
pub fn plan(
    toolchain: Hash,
    resolved: &Resolved,
    wanted: &[String],
    std: &StdModules,
    scan: &mut ScanAll,
    &Asks { importer, problems, missing }: &Asks,
) -> Result<Vec<Node>> {
    let mut is_wanted: BTreeSet<&str> = resolved.libraries.iter().map(|l| l.name.as_str()).collect();
    is_wanted.retain(|name| wanted.iter().any(|w| w == name));
    let programs = is_wanted.iter().filter(|name| resolved.library(name).kind.is_linked());
    let programs: Vec<&str> = programs.copied().collect();
    is_wanted.extend(programs.iter().flat_map(|name| resolved.linked(name)).map(|l| l.name.as_str()));
    let pool = reachable(resolved, wanted);
    let in_pool = |l: &&Library| pool.contains(l.name.as_str());
    let units: Vec<&Unit> = resolved.libraries.iter().filter(in_pool).flat_map(|l| &l.units).collect();
    let own: Vec<Scan> =
        scan(&units.iter().map(|u| Wanted { unit: u, context_flags: &u.context_flags }).collect::<Vec<_>>())?;

    // An import that is not found is then no wonder.
    let some_unknown = own.iter().any(|scan| scan.failed == Some(true));

    let mut planner =
        Planner { toolchain, resolved, importer, providers: HashMap::new(), jobs: Vec::new(), index: HashMap::new() };
    for (name, unit) in &std.modules {
        // Programs link its objects, whose BMIs then serve importers with the same flags.
        let own = (resolved.std_is_linked || !programs.is_empty())
            .then(|| context(toolchain, &context_flags(&unit.context_flags)));
        planner.providers.insert(name.clone(), Provider { unit, own });
    }
    // Whoever imports the module of a variant gets the original's interface, built with their own flags.
    let variants = resolved.libraries.iter().filter(|l| l.variant_of.is_some());
    let variants: BTreeSet<&str> = variants.map(|l| l.name.as_str()).collect();
    for (unit, scan) in units.iter().zip(&own) {
        if let Some(module) = scan.provides.as_ref().filter(|_| !variants.contains(unit.library.as_str())) {
            let context = context(toolchain, &context_flags(&unit.context_flags));
            if let Some(other) = planner.providers.insert(module.clone(), Provider { unit, own: Some(context) }) {
                fail!("module `{module}` is provided by both {} and {}", other.unit.source, unit.source);
            }
        }
    }
    for (unit, scan) in units.iter().zip(own) {
        if is_wanted.contains(unit.library.as_str()) {
            planner.compile(unit, scan);
        }
    }

    if !programs.is_empty() {
        let scans = planner.jobs.iter().flat_map(|j| &j.scan);
        let used: BTreeSet<&String> = scans.flat_map(|s| &s.requires).collect();
        let used: Vec<&Unit> = std.modules.iter().filter(|(name, _)| used.contains(name)).map(|(_, u)| u).collect();
        let all: Vec<Wanted> = used.iter().map(|u| Wanted { unit: u, context_flags: &u.context_flags }).collect();
        for (unit, scan) in used.iter().zip(scan(&all)?) {
            planner.compile(unit, scan);
        }
    }

    // Each round finds the modules the last round's jobs import, and scans those needed with new flags.
    let mut done = 0;
    let mut elsewhere = Elsewhere::new(resolved, &pool);
    let mut errors: Vec<String> = Vec::new();
    while done < planner.jobs.len() {
        let round = done..planner.jobs.len();
        done = round.end;
        let mut foreign: Vec<(usize, &Unit)> = Vec::new();
        for job in round {
            for module in planner.jobs[job].scan.as_ref().map(|s| s.requires.clone()).unwrap_or_default() {
                let known = match planner.providers.get(&module) {
                    None if some_unknown => {
                        planner.jobs[job].broken = true;
                        continue;
                    }
                    None => {
                        let so_far = problems.map_or(0, |p| p.lock().unwrap().len());
                        let found = elsewhere.find(&module, scan);
                        // Those of other libraries' scans are not asked for.
                        problems.inspect(|p| p.lock().unwrap().truncate(so_far));
                        Err(planner.unknown(&planner.jobs[job], &module, found, std))
                    }
                    Some(provider) => planner
                        .check_listed(&planner.jobs[job], provider.unit, &module, std)
                        .map(|()| (provider.unit, provider.own)),
                };
                let (unit, own_context) = match known {
                    Ok(known) => known,
                    Err(trouble) => {
                        let text = match trouble {
                            Trouble::Other(e) => e.0,
                            Trouble::Missing(import) => {
                                missing.lock().unwrap().insert(import.clone());
                                import.text
                            }
                        };
                        match problems {
                            Some(problems) => problems.lock().unwrap().push(text),
                            None if !errors.contains(&text) => errors.push(text),
                            None => {}
                        }
                        planner.jobs[job].broken = true;
                        continue;
                    }
                };
                let context = planner.jobs[job].context;
                let key = (unit.library.as_str(), unit.source.as_str(), Some(context));
                let own_key = (unit.library.as_str(), unit.source.as_str(), None);
                let index = if own_context == Some(context) {
                    match planner.index.get(&own_key) {
                        Some(index) => *index,
                        None => {
                            let index = planner.add(own_key, unit, Action::Compile { bmi: true });
                            planner.jobs[index].flags = unit.context_flags.clone();
                            foreign.push((index, unit));
                            index
                        }
                    }
                } else if let Some(index) = planner.index.get(&key) {
                    *index
                } else {
                    let index = planner.add(key, unit, Action::Bmi);
                    planner.jobs[index].flags = context_flags(&planner.jobs[job].context_flags());
                    foreign.push((index, unit));
                    index
                };
                planner.jobs[index].context = context;
                planner.jobs[job].imports.push((module, index));
            }
        }
        let wanted: Vec<(Vec<String>, &Unit)> =
            foreign.iter().map(|(i, u)| (planner.jobs[*i].flags.clone(), *u)).collect();
        let wanted: Vec<Wanted> = wanted.iter().map(|(f, unit)| Wanted { unit, context_flags: f }).collect();
        let scans = match scan(&wanted) {
            Ok(scans) => scans,
            Err(e) => {
                errors.push(e.0);
                break;
            }
        };
        for ((index, unit), scan) in foreign.into_iter().zip(scans) {
            let job = &mut planner.jobs[index];
            job.context_len = job.flags.len();
            job.flags.extend(unit.local_flags.iter().cloned());
            job.scan = Some(scan);
        }
    }
    if !errors.is_empty() {
        // Whoever prints it says what the first line is.
        fail!("{}", errors.join("\nerror: "));
    }
    planner.finish(&is_wanted, std)
}

/// The modules of the libraries outside a plan, scanned only as far as it takes to find those asked for.
struct Elsewhere<'a> {
    unseen: Box<dyn Iterator<Item = &'a Unit> + 'a>,
    seen: HashMap<String, &'a Unit>,
}

impl<'a> Elsewhere<'a> {
    fn new(resolved: &'a Resolved, pool: &'a BTreeSet<&str>) -> Elsewhere<'a> {
        let others = resolved.libraries.iter().filter(|l| !pool.contains(l.name.as_str()));
        Elsewhere { unseen: Box::new(others.flat_map(|l| &l.units)), seen: HashMap::new() }
    }

    /// The source of `module`.
    fn find(&mut self, module: &str, scan: &mut ScanAll) -> Option<&'a Unit> {
        while !self.seen.contains_key(module) {
            let unit = self.unseen.next()?;
            // One by one, as some may not even be there to scan.
            let scans = scan(&[Wanted { unit, context_flags: &unit.context_flags }]);
            if let Some(module) = scans.ok().and_then(|mut scans| scans.pop()?.provides) {
                self.seen.entry(module).or_insert(unit);
            }
        }
        self.seen.get(module).copied()
    }
}

/// `wanted`'s libraries, and all those they depend on.
pub fn reachable<'a>(resolved: &'a Resolved, wanted: &[String]) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let mut pending: Vec<&str> = resolved.libraries.iter().map(|l| l.name.as_str()).collect();
    pending.retain(|name| wanted.iter().any(|w| w == name));
    while let Some(name) = pending.pop() {
        if found.insert(name) {
            let library = resolved.library(name);
            pending.extend(library.visible.iter().chain(&library.links).map(|d| d.as_str()));
        }
    }
    found
}

struct Provider<'a> {
    unit: &'a Unit,
    /// The context its own library compiles it in. None for `std`, which has none.
    own: Option<Hash>,
}

/// A library's source and the context it is compiled in for others, or None for its own compile.
type Key<'a> = (&'a str, &'a str, Option<Hash>);

struct Job<'a> {
    unit: &'a Unit,
    action: Action,
    flags: Vec<String>,
    /// How many of `flags` are the context's; the rest are the source's own.
    context_len: usize,
    context: Hash,
    scan: Option<Scan>,
    imports: Vec<(String, usize)>,
    /// Whether an import of its was not found.
    broken: bool,
}

impl Job<'_> {
    fn context_flags(&self) -> Vec<String> {
        self.flags[..self.context_len].to_vec()
    }
}

struct Planner<'a> {
    toolchain: Hash,
    resolved: &'a Resolved,
    importer: &'a dyn Fn(&str, &str) -> String,
    providers: HashMap<String, Provider<'a>>,
    jobs: Vec<Job<'a>>,
    index: HashMap<Key<'a>, usize>,
}

impl<'a> Planner<'a> {
    fn add(&mut self, key: Key<'a>, unit: &'a Unit, action: Action) -> usize {
        let index = self.jobs.len();
        let context = context(self.toolchain, &[]);
        self.jobs.push(Job {
            unit,
            action,
            flags: vec![],
            context_len: 0,
            context,
            scan: None,
            imports: vec![],
            broken: false,
        });
        self.index.insert(key, index);
        index
    }

    fn compile(&mut self, unit: &'a Unit, scan: Scan) {
        let index =
            self.add((&unit.library, &unit.source, None), unit, Action::Compile { bmi: scan.provides.is_some() });
        let context = context(self.toolchain, &context_flags(&unit.context_flags));
        let job = &mut self.jobs[index];
        job.context = context;
        job.context_len = unit.context_flags.len();
        job.flags = unit.context_flags.iter().chain(&unit.local_flags).cloned().collect();
        job.scan = Some(scan);
    }

    /// A library may import only from those it lists, so that its robin.toml says what it uses.
    fn check_listed(
        &self,
        job: &Job,
        provider: &Unit,
        module: &str,
        std: &StdModules,
    ) -> std::result::Result<(), Trouble> {
        let from_std = |unit: &Unit| std.modules.iter().any(|(_, u)| u == unit);
        if job.unit.library == provider.library || from_std(provider) || from_std(job.unit) {
            return Ok(());
        }
        let target = self.resolved.library(&job.unit.library);
        if target.visible.contains(&provider.library) {
            return Ok(());
        }
        let text = format!(
            "{} imports `{module}` from library `{1}`, which library `{2}` does not list; add it in {3}: deps = [\"{1}\"]",
            (self.importer)(&job.unit.source, module),
            provider.library,
            target.name,
            target.file
        );
        Err(Trouble::Missing(Missing { target: target.name.clone(), provider: provider.library.clone(), text }))
    }

    /// Why there is no `module`, which nothing in the pool provides. `found` is a source elsewhere that does.
    fn unknown(&self, job: &Job, module: &str, found: Option<&Unit>, std: &StdModules) -> Trouble {
        if let Some(Err(trouble)) = found.map(|unit| self.check_listed(job, unit, module, std)) {
            return trouble;
        }
        let importer = (self.importer)(&job.unit.source, module);
        Trouble::Other(crate::Error(format!("{importer} imports `{module}`, which nothing in this build provides")))
    }

    /// Orders the jobs, and adds an archive for each wanted library that has any objects and a link for each wanted
    /// executable.
    fn finish(self, wanted: &BTreeSet<&str>, std: &'a StdModules) -> Result<Vec<Node>> {
        let from_std = |module: &String| std.modules.iter().any(|(name, _)| name == module);
        let imports_std = |job: &&Job| job.scan.iter().flat_map(|s| &s.requires).any(from_std);
        let std_users: BTreeSet<&str> = self.jobs.iter().filter(imports_std).map(|j| j.unit.library.as_str()).collect();
        let mut order = Vec::new();
        let mut state = vec![Mark::New; self.jobs.len()];
        for start in 0..self.jobs.len() {
            self.visit(start, &mut state, &mut order, &mut Vec::new())?;
        }
        let target = |action, name: &str, deps| Node {
            action,
            subject: name.into(),
            library: name.into(),
            language: Language::Cxx,
            flags: vec![],
            context_len: 0,
            context: context(self.toolchain, &[]),
            scan: None,
            deps,
            broken: self.resolved.library(name).broken,
        };
        let mut nodes: Vec<Node> = Vec::new();
        let mut archives: HashMap<&str, usize> = HashMap::new();
        // Cargo comes first, since it may take long and waits for nothing.
        let wanted = || self.resolved.libraries.iter().filter(|l| wanted.contains(l.name.as_str()));
        for library in wanted().filter(|l| l.kind == Kind::Cargo) {
            archives.insert(&library.name, nodes.len());
            nodes.push(target(Action::Cargo, &library.name, vec![]));
        }
        let mut place = vec![0; order.len()];
        for (at, job) in order.iter().enumerate() {
            place[*job] = nodes.len() + at;
        }
        let mut jobs: Vec<Option<Job>> = self.jobs.into_iter().map(Some).collect();
        for index in order {
            let job = jobs[index].take().expect("each job is ordered once");
            let mut deps: Vec<usize> = job.imports.iter().map(|(_, i)| place[*i]).collect();
            deps.sort();
            deps.dedup();
            nodes.push(Node {
                action: job.action,
                subject: job.unit.source.clone(),
                language: job.unit.language,
                library: job.unit.library.clone(),
                flags: job.flags,
                context_len: job.context_len,
                context: job.context,
                broken: job.broken || job.scan.as_ref().is_some_and(|scan| scan.failed.is_some()),
                scan: job.scan,
                deps,
            });
        }
        // Dependencies come first, so a program's libraries are known by then.
        for library in wanted() {
            // In the order the library lists its sources.
            let object = |unit: &'a Unit| self.index.get(&(unit.library.as_str(), unit.source.as_str(), None));
            let mut deps: Vec<usize> = library.units.iter().filter_map(object).map(|job| place[*job]).collect();
            let action = match library.kind {
                Kind::Cargo => continue,
                Kind::Library if deps.is_empty() => continue,
                Kind::Library => Action::Archive,
                Kind::Executable | Kind::Plugin | Kind::LinkList => {
                    let linked = self.resolved.linked(&library.name);
                    deps.extend(linked.iter().filter_map(|l| archives.get(l.name.as_str())));
                    if linked.iter().any(|l| std_users.contains(l.name.as_str()))
                        || std_users.contains(library.name.as_str())
                    {
                        deps.extend(std.modules.iter().filter_map(|(_, unit)| object(unit)).map(|job| place[*job]));
                    }
                    if library.kind == Kind::LinkList { Action::List } else { Action::Link }
                }
            };
            // A library without objects has no node to say so.
            let broken = library.kind.is_linked() && self.resolved.linked(&library.name).iter().any(|l| l.broken);
            archives.insert(&library.name, nodes.len());
            let node = target(action, &library.name, deps);
            nodes.push(Node { broken: node.broken || broken, ..node });
        }
        Ok(nodes)
    }

    fn visit(&self, job: usize, state: &mut [Mark], order: &mut Vec<usize>, path: &mut Vec<usize>) -> Result<()> {
        match state[job] {
            Mark::Done => return Ok(()),
            Mark::Open => {
                let from = path.iter().position(|j| *j == job).unwrap_or(0);
                let mut names: Vec<String> = path[from..].iter().map(|j| self.name(*j)).collect();
                names.push(self.name(job));
                fail!("modules import each other: {}", names.join(" -> "));
            }
            Mark::New => {}
        }
        state[job] = Mark::Open;
        path.push(job);
        for (_, import) in &self.jobs[job].imports {
            self.visit(*import, state, order, path)?;
        }
        path.pop();
        state[job] = Mark::Done;
        order.push(job);
        Ok(())
    }

    fn name(&self, job: usize) -> String {
        let job = &self.jobs[job];
        job.scan.as_ref().and_then(|s| s.provides.clone()).unwrap_or(job.unit.source.clone())
    }
}

#[derive(Clone, Copy)]
enum Mark {
    New,
    Open,
    Done,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// `library[!flag]: source=provides<import,import source...` separated by `;`, dependencies after `>`.
    fn build(text: &str) -> (Resolved, HashMap<String, Scan>) {
        let (mut libraries, mut scans) = (Vec::new(), HashMap::new());
        for line in text.split(';').map(str::trim).filter(|l| !l.is_empty()) {
            let (head, sources) = line.split_once(':').unwrap();
            let (head, deps) = head.split_once('>').unwrap_or((head, ""));
            let (name, flag) = head.split_once('!').unwrap_or((head, ""));
            let mut units = Vec::new();
            for source in sources.split_whitespace() {
                let (left, imports) = source.split_once('<').unwrap_or((source, ""));
                let (file, provides) = left.split_once('=').unwrap_or((left, ""));
                let mut context_flags = vec!["-O2".to_string()];
                context_flags.extend((!flag.is_empty()).then(|| flag.to_string()));
                units.push(Unit {
                    library: name.into(),
                    source: file.into(),
                    language: Language::Cxx,
                    context_flags,
                    local_flags: vec![format!("-D{name}")],
                    ..Default::default()
                });
                scans.insert(file.to_string(), scan(provides, imports));
            }
            let visible = deps.split(',').filter(|d| !d.is_empty()).map(String::from).collect();
            libraries.push(Library {
                name: name.into(),
                units,
                visible,
                file: format!("{name}/robin.toml"),
                ..Default::default()
            });
        }
        let resolved = Resolved {
            build: "b".into(),
            profile: "debug".into(),
            toolchain: "t".into(),
            compiler: Default::default(),
            platform: "p".into(),
            emulator: vec![],
            options: BTreeMap::new(),
            libraries,
            elsewhere: BTreeMap::new(),
            commands: BTreeMap::new(),
            std: None,
            platform_flags: vec![],
            std_flags: vec![],
            std_is_linked: false,
            link_flags: vec![],
            tests: BTreeMap::new(),
            products: BTreeMap::new(),
        };
        (resolved, scans)
    }

    fn scan(provides: &str, imports: &str) -> Scan {
        Scan {
            said: String::new(),
            deps: vec![],
            provides: (!provides.is_empty()).then(|| provides.replace('/', ":")),
            requires: imports.split(',').filter(|i| !i.is_empty()).map(|i| i.replace('/', ":")).collect(),
            failed: None,
        }
    }

    fn std_modules() -> StdModules {
        let unit = |source: &str| Unit {
            library: "std".into(),
            source: source.into(),
            language: Language::Cxx,
            context_flags: vec![],
            local_flags: vec!["-Wno-reserved-module-identifier".into()],
            ..Default::default()
        };
        StdModules { modules: vec![("std".into(), unit("std.cppm")), ("std.compat".into(), unit("compat.cppm"))] }
    }

    /// The nodes for `wanted`, or for every library if it is empty.
    fn try_plan(text: &str, wanted: &[&str]) -> Result<Vec<Node>> {
        let (resolved, mut scans) = build(text);
        scans.insert("std.cppm".into(), scan("std", ""));
        scans.insert("compat.cppm".into(), scan("std.compat", "std"));
        let all = || resolved.libraries.iter().map(|l| l.name.clone()).collect();
        let wanted: Vec<String> =
            if wanted.is_empty() { all() } else { wanted.iter().map(|w| w.to_string()).collect() };
        plan(
            Hash::of(&[]),
            &resolved,
            &wanted,
            &std_modules(),
            &mut |all| Ok(all.iter().map(|w| scans[&w.unit.source].clone()).collect()),
            &Asks { importer: &|source, _| source.into(), problems: None, missing: &Mutex::default() },
        )
    }

    /// Each node as `kind subject[flags]`, checking that dependencies come first.
    fn show(nodes: &[Node]) -> Vec<String> {
        for (i, n) in nodes.iter().enumerate() {
            assert!(n.deps.iter().all(|d| *d < i));
        }
        let mut all: Vec<String> = nodes
            .iter()
            .map(|n| match n.action {
                Action::Compile { bmi } => format!("{} {}", if bmi { "object+bmi" } else { "object" }, n.subject),
                Action::Bmi => format!("bmi {} {}", n.subject, n.flags.join(" ")),
                Action::Archive => format!("archive {}", n.subject),
                Action::Link => format!("link {}", n.subject),
                Action::List => format!("list {}", n.subject),
                Action::Cargo => format!("cargo {}", n.subject),
            })
            .collect();
        all.sort();
        all
    }

    fn error(text: &str) -> String {
        try_plan(text, &[]).unwrap_err().to_string()
    }

    #[test]
    fn same_context_shares_one_bmi() {
        let nodes = try_plan("a: a.cppm=a; b>a: b.cpp<a c.cpp<a", &[]).unwrap();
        assert_eq!(show(&nodes), ["archive a", "archive b", "object b.cpp", "object c.cpp", "object+bmi a.cppm"]);
        let archive = nodes.iter().find(|n| n.subject == "b").unwrap();
        assert_eq!(archive.deps.len(), 2);
    }

    #[test]
    fn different_context_adds_bmis_for_everything_reached() {
        let nodes = try_plan("a: a.cppm=a<a/p p.cppm=a/p<std.compat; b!-marm>a: b.cpp<a", &["b"]).unwrap();
        assert_eq!(
            show(&nodes),
            [
                "archive b",
                "bmi a.cppm -O2 -marm -Da",
                "bmi compat.cppm -O2 -marm -Wno-reserved-module-identifier",
                "bmi p.cppm -O2 -marm -Da",
                "bmi std.cppm -O2 -marm -Wno-reserved-module-identifier",
                "object b.cpp",
            ]
        );
    }

    #[test]
    fn object_is_built_once_whatever_the_importers() {
        let nodes = try_plan("a: a.cppm=a; b!-marm>a: b.cpp<a; c!-mthumb>a: c.cpp<a; d>a: d.cpp<a", &[]).unwrap();
        let all = show(&nodes);
        assert_eq!(all.iter().filter(|n| *n == "object+bmi a.cppm").count(), 1);
        assert_eq!(all.iter().filter(|n| n.starts_with("bmi a.cppm")).count(), 2);
    }

    #[test]
    fn unknown_flag_changes_the_context() {
        let flags = |all: &str| context_flags(&all.split(' ').map(String::from).collect::<Vec<_>>()).join(" ");
        assert_eq!(flags("-O2 -fnew-thing"), "-O2 -fnew-thing");
        assert_eq!(flags("-Wall -O2 -Werror=switch -fcolor-diagnostics -fmessage-length=0 -fdiagnostics-color"), "-O2");
        assert_eq!(flags("-Wp,-DX -Wa,-x"), "-Wp,-DX -Wa,-x");
        assert_eq!(flags("-Xclang -Wfoo -mllvm -Wbar -Wbaz"), "-Xclang -Wfoo -mllvm -Wbar");
        let id = Hash::of(&[]);
        assert_ne!(context(id, &["-a".into(), "-b".into()]), context(id, &["-b".into(), "-a".into()]));
    }

    #[test]
    fn warning_flags_do_not_split_contexts() {
        let nodes = try_plan("a!-Wall: a.cppm=a; b!-Wextra>a: b.cpp<a", &[]).unwrap();
        assert_eq!(show(&nodes), ["archive a", "archive b", "object b.cpp", "object+bmi a.cppm"]);
    }

    #[test]
    fn a_module_is_scanned_with_its_importers_flags() {
        let (resolved, _) = build("a: a.cppm=a; x: x.cppm=x; b!-marm>a: b.cpp<a");
        let mut resolved = resolved;
        resolved.libraries[0].visible.insert("x".into());
        let nodes = plan(
            Hash::of(&[]),
            &resolved,
            &["b".into()],
            &StdModules::default(),
            &mut |all| {
                let answer = |w: &Wanted| match w.unit.source.as_str() {
                    "a.cppm" if w.context_flags.contains(&"-marm".to_string()) => scan("a", "x"), // #ifdef __arm__
                    "a.cppm" => scan("a", ""),
                    "x.cppm" => scan("x", ""),
                    _ => scan("", "a"),
                };
                Ok(all.iter().map(answer).collect())
            },
            &Asks { importer: &|source, _| source.into(), problems: None, missing: &Mutex::default() },
        );
        assert!(show(&nodes.unwrap()).contains(&"bmi x.cppm -O2 -marm -Dx".to_string()));
    }

    #[test]
    fn import_from_unlisted_library_names_the_missing_line() {
        let e = error("site: s.cppm=site; log>site: l.cppm=log<site; app>log: app.cpp<site");
        assert!(e.contains("app.cpp") && e.contains("deps = [\"site\"]") && e.contains("app/robin.toml"), "{e}");
        let text = "site: s.cppm=site; app: app.cpp<site";
        let e = try_plan(text, &["app"]).unwrap_err().to_string();
        assert!(e.contains("deps = [\"site\"]"), "found even when `site` is not being built: {e}");
    }

    #[test]
    fn unknown_module_names_the_importer() {
        let e = error("a: a.cpp<ghost");
        assert!(e.contains("a.cpp") && e.contains("ghost"), "{e}");
    }

    /// Plans `c` and says what is wrong, and which sources it scanned. Those of `broken` cannot be with `-marm`.
    fn failure(text: &str, broken: &str) -> (String, Vec<String>) {
        let (resolved, scans) = build(text);
        let mut scanned = Vec::new();
        let asks = Asks { importer: &|source, _| source.into(), problems: None, missing: &Mutex::default() };
        let mut scan_all = |all: &[Wanted]| {
            let one = |w: &Wanted| {
                scanned.push(w.unit.source.clone());
                if w.unit.source == broken && w.context_flags.contains(&"-marm".to_string()) {
                    fail!("cannot scan {broken}");
                }
                Ok(scans[&w.unit.source].clone())
            };
            all.iter().map(one).collect()
        };
        let nodes = plan(Hash::of(&[]), &resolved, &["c".into()], &StdModules::default(), &mut scan_all, &asks);
        let e = nodes.expect_err("it is wrong").to_string();
        (e, scanned)
    }

    #[test]
    fn the_search_for_a_module_ends_where_it_is() {
        let (e, scanned) = failure("a: a.cppm=a; b: b.cppm=b; z: z.cppm=z; c: c.cpp<b d.cpp<a", "");
        assert!(e.contains("deps = [\"a\"]") && e.contains("deps = [\"b\"]"), "{e}");
        assert_eq!(scanned, ["c.cpp", "d.cpp", "a.cppm", "b.cppm"]);
    }

    #[test]
    fn a_scan_that_fails_hides_no_import_problem() {
        let (e, _) = failure("a: a.cppm=a; x: x.cppm=x; c!-marm>x: c.cpp<a d.cpp<x", "x.cppm");
        assert!(e.contains("deps = [\"a\"]") && e.contains("\nerror: cannot scan x.cppm"), "{e}");
    }

    #[test]
    fn module_provided_twice_names_both_files() {
        let e = error("a: a.cppm=m; b: b.cppm=m");
        assert!(e.contains("a.cppm") && e.contains("b.cppm") && e.contains('m'), "{e}");
    }

    #[test]
    fn import_cycle_lists_its_modules() {
        let e = error("a: a.cppm=a<b b.cppm=b<c c.cppm=c<b");
        assert!(e.contains("b -> c -> b"), "{e}");
    }

    #[test]
    fn one_source_in_two_libraries_makes_two_objects() {
        let nodes = try_plan("a: s.cpp; b!-marm: s.cpp", &[]).unwrap();
        assert_eq!(show(&nodes), ["archive a", "archive b", "object s.cpp", "object s.cpp"]);
        let archives: Vec<&Node> = nodes.iter().filter(|n| n.action == Action::Archive).collect();
        assert!(archives.iter().all(|a| a.deps.len() == 1 && nodes[a.deps[0]].library == a.library));
    }

    #[test]
    fn a_library_without_sources_makes_nothing() {
        assert_eq!(show(&try_plan("h: ; a>h: a.cpp", &[]).unwrap()), ["archive a", "object a.cpp"]);
    }
}
