//! Runs a build: commands, scans, compiles and archives, each only if the cache has no answer.
use crate::budget::{Budget, Claims, Limits};
use crate::cache::{Cache, Kind};
use crate::files::{self, Files, Hash};
use crate::graph::{self, Action, Node, Wanted};
use crate::manifest::{Workspace, plain};
use crate::process::{Cmd, Done, Long, find_program, run};
use crate::resolve::{Language, Resolved, Unit, expand};
use crate::scan::{Scan, Scanner, imports, is_module_unit, parse_depfile};
use crate::toolchain::{self, Toolchain};
use crate::{Error, Result, fail, progress, std_provider, tidy, trim};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod cargo;
pub mod compdb;
mod link;
mod link_list;
pub mod query;

pub struct Options {
    pub jobs: usize,
    pub limits: Limits,
    pub keep_going: bool,
    pub rehash: bool,
    pub verbose: bool,
    /// Whether to run every command once more with only the files it declares.
    pub check_inputs: bool,
    pub cache: PathBuf,
    /// How many bytes the cache may hold.
    pub cache_limit: u64,
}

/// Some or, if `targets` is empty, all of a build's libraries.
pub struct Request {
    pub resolved: Resolved,
    pub targets: Vec<String>,
}

#[derive(Serialize)]
pub struct Report {
    pub units: usize,
    pub scans: usize,
    pub ran: Vec<Ran>,
    pub failures: Vec<String>,
    pub ms: u64,
    /// Where the executables are, by build and name. No other build changes them there.
    #[serde(skip)]
    pub programs: BTreeMap<(String, String), String>,
}

/// An action that was run rather than taken from the cache.
#[derive(Clone, Serialize)]
pub struct Ran {
    pub kind: &'static str,
    pub subject: String,
    pub context: Hash,
}

pub fn build(ws: &Workspace, requests: Vec<Request>, options: &Options) -> Result<Report> {
    let cache = Cache::open(&options.cache)?;
    let ((units, failures), mut report, placed) =
        session(ws, options, &cache, options.keep_going, |runner| runner.build(&requests))?;
    if failures.is_empty() {
        let is_wanted = |build: &str, path: &str, owner: &str| !ws.whole || tidy::is_wanted(ws, build, path, owner);
        tidy::outputs(&ws.root, &cache, placed, |build| ws.builds.contains_key(build), is_wanted);
        tidy::sweep(&ws.root, &cache);
        if ws.whole {
            tidy::compile_commands(ws);
        }
    }
    (report.units, report.failures) = (units, failures);
    Ok(report)
}

/// What a run put in each build's folder of outputs, or found there.
type AllPlaced = BTreeMap<String, tidy::Placed>;

/// Does `work` again while it says in `lost` that the cache is damaged or a scan in it is wrong, but then with `verify`,
/// which is to trust nothing in it unread. Another build may be removing things from it, so once more may not do.
fn until_kept<T>(lost: &AtomicBool, verify: &AtomicBool, work: impl Fn() -> T) -> T {
    let mut done = work();
    for _ in 0..3 {
        if !lost.swap(false, Ordering::Relaxed) {
            break;
        }
        verify.store(true, Ordering::Relaxed);
        done = work();
    }
    done
}

/// Does `work`, and tidies up after it. If `lenient`, commands that fail, sources that cannot be scanned and imports
/// that cannot be found are only noted. The report still lacks the units and the failures.
fn session<T>(
    ws: &Workspace,
    options: &Options,
    cache: &Cache,
    lenient: bool,
    work: impl Fn(&Runner) -> Result<T>,
) -> Result<(T, Report, AllPlaced)> {
    let begun = Instant::now();
    let scratch = format!(".robin/tmp/{}", cache.scratch_name());
    let make = |path: &str| {
        std::fs::create_dir_all(ws.root.join(path)).map_err(|e| Error(format!("cannot create {path}: {e}")))
    };
    cache.sweep(&ws.root.join(".robin/tmp"));
    make(&scratch)?;
    let ignore = ws.root.join(".robin/.gitignore");
    if !ignore.is_file() {
        std::fs::write(&ignore, "*\n").map_err(|e| Error(format!("cannot write {}: {e}", ignore.display())))?;
    }
    let runner = Runner {
        ws,
        options,
        files: Files::open(&ws.root, options.rehash),
        budget: Budget::new(cache, options.limits),
        claims: Claims::new(cache),
        cache,
        lost: AtomicBool::new(false),
        verify: AtomicBool::new(false),
        scratch,
        scans: AtomicUsize::new(0),
        ran: Mutex::default(),
        problems: lenient.then(Mutex::default),
        module_units: Mutex::default(),
        distrusted: Mutex::default(),
        failed_commands: Mutex::default(),
        shown: Mutex::default(),
        flag_files: Mutex::default(),
        search_folders: Mutex::default(),
        programs: Mutex::default(),
        placed: Mutex::default(),
        cargo_ready: Mutex::default(),
    };
    let done = until_kept(&runner.lost, &runner.verify, || work(&runner));
    progress::begin(0);
    let saved = runner.files.save(&ws.root.join(&runner.scratch).join("hashes"), tidy::is_due(&ws.root));
    let _ = std::fs::remove_dir_all(ws.root.join(&runner.scratch));
    trim::after_build(cache, options.cache_limit);
    let done = done?;
    saved?;
    let report = Report {
        units: 0,
        failures: vec![],
        scans: runner.scans.into_inner(),
        ran: runner.ran.into_inner().unwrap(),
        ms: begun.elapsed().as_millis() as u64,
        programs: runner.programs.into_inner().unwrap(),
    };
    Ok((done, report, runner.placed.into_inner().unwrap()))
}

struct Runner<'a> {
    ws: &'a Workspace,
    options: &'a Options,
    files: Files,
    cache: &'a Cache,
    budget: Budget<'a>,
    claims: Claims,
    /// Whether contents the cache said it had turned out to be missing or damaged.
    lost: AtomicBool,
    /// Whether to read stored contents before relying on them.
    verify: AtomicBool,
    /// This run's folder for unfinished files, relative to the root.
    scratch: String,
    scans: AtomicUsize,
    ran: Mutex<Vec<Ran>>,
    /// If the work goes on without what is wrong, what that was.
    problems: Option<Mutex<Vec<String>>>,
    module_units: Mutex<HashMap<String, bool>>,
    /// Sources whose stored scans missed a file that the compiler read.
    distrusted: Mutex<HashSet<String>>,
    /// The commands that failed in this attempt. Several builds may use one.
    failed_commands: Mutex<HashMap<Hash, Error>>,
    /// The results whose messages this run has shown.
    shown: Mutex<HashSet<Hash>>,
    /// The files each flag names.
    flag_files: Mutex<HashMap<String, Vec<String>>>,
    /// The folders clang searches, by its path and flags.
    search_folders: Mutex<HashMap<Vec<String>, Vec<String>>>,
    programs: Mutex<BTreeMap<(String, String), String>>,
    placed: Mutex<AllPlaced>,
    /// The folders in which this run has seen to it that Cargo's toolchain is installed.
    cargo_ready: Mutex<HashSet<String>>,
}

/// One build, ready to run.
struct Planned {
    build: String,
    toolchain: Toolchain,
    common: Common,
    nodes: Vec<Node>,
    /// Where the linker is and what stands for its contents, if anything is linked.
    linker: Option<(String, Hash)>,
    resolved: Resolved,
    /// The targets asked for by name; all, if there are none.
    wanted: Vec<String>,
}

/// The flags that a build gives every compile.
#[derive(Default)]
struct Common {
    /// The toolchain's.
    all: Vec<String>,
    /// What makes `import std` work, for C++ only.
    cxx: Vec<String>,
    module_unit: Vec<String>,
}

/// What an action leaves for those that depend on it.
#[derive(Default, Clone)]
struct Made {
    object: Option<Hash>,
    archive: Option<Hash>,
    /// Every module its importers reach through it, itself included, with its BMI.
    modules: BTreeMap<String, Hash>,
}

#[derive(Serialize, Deserialize)]
struct Compiled {
    object: Option<Hash>,
    bmi: Option<Hash>,
    /// What the compiler said, such as warnings.
    said: String,
}

/// What a command or a link made, given the contents of the files it listed as read.
#[derive(Clone, Serialize, Deserialize)]
struct Generated {
    deps: Vec<(String, Hash)>,
    /// Files it looked for and did not find.
    absent: Vec<String>,
    outputs: Vec<(String, Hash)>,
    said: String,
}

/// How an attempt at some work went.
pub(crate) enum Turn<T> {
    Done(T),
    /// Someone else is doing it.
    Claimed,
    /// There is no room for it now.
    Full,
}

/// How long to wait before looking again at what other processes are doing.
const AGAIN: Duration = Duration::from_millis(20);

/// What an action that has not run before is taken to need.
pub(crate) const SMALL: u64 = 200 << 20;
const LARGE: u64 = 1 << 30;

const HEADERS: [&str; 11] = ["h", "hh", "hpp", "hxx", "h++", "inc", "inl", "ipp", "tpp", "txx", "tcc"];

fn extension(path: &str) -> &str {
    files::name(path).rsplit_once('.').map_or("", |(_, extension)| extension)
}

impl Runner<'_> {
    fn build(&self, requests: &[Request]) -> Result<(usize, Vec<String>)> {
        self.forget_problems();
        let mut plans = Vec::new();
        for request in requests {
            let ready = || -> Result<Planned> {
                let mut plan = self.plan(request)?;
                if plan.nodes.iter().any(|n| n.action == Action::Link) {
                    let (toolchain, root) = (&plan.resolved.toolchain, &self.ws.root);
                    plan.linker = Some(toolchain::linker(toolchain, root, &self.files, self.cache)?);
                }
                Ok(plan)
            };
            match ready() {
                Ok(plan) => plans.push(plan),
                Err(e) => self.go_on_without(e)?,
            }
        }
        let units = plans.iter().flat_map(|p| &p.nodes).filter(|n| matches!(n.action, Action::Compile { .. })).count();
        // One graph for all builds, each build's nodes after the last one's.
        let mut all: Vec<(&Planned, &Node)> = Vec::new();
        let mut deps: Vec<Vec<usize>> = Vec::new();
        for plan in &plans {
            let start = all.len();
            all.extend(plan.nodes.iter().map(|n| (plan, n)));
            deps.extend(plan.nodes.iter().map(|n| n.deps.iter().map(|d| d + start).collect()));
        }
        // Each comes after those it depends on.
        let mut skipped: Vec<bool> = Vec::new();
        for (i, (_, node)) in all.iter().enumerate() {
            skipped.push(node.broken || deps[i].iter().any(|dep| skipped[*dep]));
        }
        let made: Vec<Mutex<Made>> = all.iter().map(|_| Mutex::default()).collect();
        let failures = schedule(&deps, self.options.jobs, self.options.keep_going, |i| {
            if skipped[i] {
                return Ok(Turn::Done(()));
            }
            let (plan, node) = all[i];
            let inputs: Vec<Made> = deps[i].iter().map(|d| made[*d].lock().unwrap().clone()).collect();
            let turn = match node.action {
                Action::Archive => self.archive(plan, node, &inputs)?,
                Action::Link => self.link(plan, node, &inputs)?,
                Action::List => self.link_list(plan, node, &inputs)?,
                Action::Cargo => self.cargo(plan, node)?,
                _ => self.compile(plan, node, &inputs)?,
            };
            Ok(match turn {
                Turn::Done(result) => {
                    *made[i].lock().unwrap() = result;
                    Turn::Done(())
                }
                Turn::Claimed => Turn::Claimed,
                Turn::Full => Turn::Full,
            })
        });
        Ok((units, self.all_problems(failures)))
    }

    /// Notes `e`, if this run goes on without what is wrong.
    fn go_on_without(&self, e: Error) -> Result<()> {
        let Some(problems) = &self.problems else { return Err(e) };
        problems.lock().unwrap().push(e.0);
        Ok(())
    }

    /// Those of the first attempt, if this is the second.
    fn forget_problems(&self) {
        self.problems.iter().for_each(|problems| problems.lock().unwrap().clear());
        self.failed_commands.lock().unwrap().clear();
    }

    /// What was noted, and then `failures`.
    fn all_problems(&self, failures: Vec<Error>) -> Vec<String> {
        let noted = self.problems.as_ref().map(|problems| std::mem::take(&mut *problems.lock().unwrap()));
        let noted = noted.unwrap_or_default().into_iter().map(|text| self.name_importer(Error(text)));
        // A source may fail in the same way with several sets of flags, and several builds may use a command.
        let mut seen = HashSet::new();
        noted.chain(failures).map(|e| e.0).filter(|text| seen.insert(text.clone())).collect()
    }

    /// Finds an answer with `known`, or else makes one with `run`, which also returns the most memory it took. The
    /// order (claim, look again, budget, run, store, release) means that nothing holding budget waits for a claim, so
    /// two builds never wait for each other.
    fn once<T>(
        &self,
        key: Hash,
        about: &[&str],
        guess: u64,
        known: impl Fn() -> Option<T>,
        run: impl FnOnce() -> Result<(T, u64)>,
    ) -> Result<Turn<T>> {
        if let Some(answer) = known() {
            return Ok(Turn::Done(answer));
        }
        let Some(_claim) = self.claims.try_claim(key)? else { return Ok(Turn::Claimed) };
        if let Some(answer) = known() {
            return Ok(Turn::Done(answer));
        }
        let stat = Hash::of(&about.iter().map(|part| part.as_bytes()).collect::<Vec<_>>());
        let last = self.cache.get::<u64>(Kind::Stats, stat);
        let Some(_slot) = self.budget.try_take(last.map_or(guess, |peak| peak + peak / 10))? else {
            return Ok(Turn::Full);
        };
        let doing = progress::doing(about[..2].join(" "));
        let (answer, peak) = run()?;
        drop(doing);
        if last != Some(peak) {
            // They only make the next guess better.
            let _ = self.cache.put(Kind::Stats, stat, &peak);
        }
        Ok(Turn::Done(answer))
    }

    fn plan(&self, request: &Request) -> Result<Planned> {
        let mut resolved = request.resolved.clone();
        let toolchain = toolchain::open(self.ws, &resolved.toolchain, &self.files, self.cache)?;
        let pool: BTreeSet<String> =
            graph::reachable(&resolved, &request.targets).into_iter().map(String::from).collect();
        resolved.libraries.retain(|l| pool.contains(&l.name) || request.targets.is_empty() || !uses_commands(l));

        // Commands run first: their outputs may be sources, headers, or `std` itself.
        let mut commands = Commands {
            runner: self,
            resolved: &resolved,
            toolchain: &toolchain,
            made: BTreeMap::new(),
            failed: BTreeMap::new(),
        };
        let mut libraries = resolved.libraries.clone();
        for library in &mut libraries {
            // `src/**` finds headers too. Those are read by whoever includes them.
            library.units.retain(|u| !HEADERS.contains(&extension(&u.source)));
        }
        for unit in libraries.iter_mut().flat_map(|l| &mut l.units) {
            let mut fill = || -> Result<()> {
                unit.source = commands.fill(&unit.source)?;
                for flag in unit.context_flags.iter_mut().chain(&mut unit.local_flags) {
                    *flag = commands.fill(flag)?;
                    refuse_indirect(flag).map_err(|e| Error(format!("library `{}`: {e}", unit.library)))?;
                }
                Ok(())
            };
            if let Err(e) = fill() {
                self.go_on_without(e)?;
                unit.broken = true;
            }
            if Language::of(&unit.source).is_none() {
                fail!("{} (library `{}`): this is not a C++, C or assembly source", unit.source, unit.library);
            }
        }
        for library in libraries.iter().filter(|l| pool.contains(&l.name)) {
            // Clang says nothing of a folder that is not there. One in a command's outputs is that command's affair.
            let missing = |dir: &&String| !dir.contains('{') && !self.ws.root.join(dir).is_dir();
            if let Some(dir) = library.include_dirs.iter().find(missing) {
                fail!(
                    "{}: {} `{}`: there is no folder `{dir}` to include from",
                    library.file,
                    library.kind,
                    library.name
                );
            }
        }
        for library in &mut libraries {
            if let Some(size) = library.unity {
                library.units = self.batch(&library.name, std::mem::take(&mut library.units), size)?;
            }
            let mut fill = || -> Result<()> {
                for flag in library.link_flags.iter_mut() {
                    *flag = commands.fill(flag)?;
                    refuse_indirect(flag).map_err(|e| Error(format!("{} `{}`: {e}", library.kind, library.name)))?;
                }
                Ok(())
            };
            if let Err(e) = fill() {
                self.go_on_without(e)?;
                library.broken = true;
            }
        }
        let everywhere = toolchain.base_flags.iter().chain(&resolved.platform_flags).chain(&resolved.link_flags);
        for flag in everywhere {
            refuse_indirect(flag).map_err(|e| Error(format!("build `{}`: {e}", resolved.build)))?;
        }
        let mut common = Common { all: toolchain.base_flags.clone(), ..Common::default() };
        let mut std_outputs = Vec::new();
        if let Some(std) = &resolved.std {
            if let Some(command) = &std.command {
                let folder = commands.folder(command)?;
                std_outputs = resolved.commands[command].outputs.iter().map(|o| format!("{folder}/{o}")).collect();
            }
            for folder in &std.include_dirs {
                common.cxx.extend(["-isystem".to_string(), commands.fill(folder)?]);
            }
            if let Some(header) = &std.include_first {
                common.cxx.extend(["-include".to_string(), commands.fill(header)?]);
            }
            common.module_unit.extend(std.module_unit_defines.iter().map(|d| format!("-D{d}")));
        }
        resolved.libraries = libraries;

        let std = std_provider::find(&resolved, &toolchain, &self.ws.root, self.cache, &std_outputs)?;
        let scratch = self.ws.root.join(&self.scratch);
        let everywhere: Vec<String> = toolchain.base_flags.iter().chain(&resolved.platform_flags).cloned().collect();
        let system = self.search_folders(&toolchain, everywhere)?;
        let scanner = Scanner {
            toolchain: &toolchain,
            files: &self.files,
            cache: self.cache,
            root: &self.ws.root,
            scratch: &scratch,
            system: &system,
            asked: Mutex::default(),
        };
        let mut scan_all = |wanted: &[Wanted]| -> Result<Vec<Scan>> {
            let found: Vec<Mutex<Option<Scan>>> = wanted.iter().map(|_| Mutex::new(None)).collect();
            let one = |i: usize| -> Result<Turn<()>> {
                let Unit { source, language, local_flags, .. } = wanted[i].unit;
                let flags = wanted[i].context_flags.iter().chain(local_flags);
                let args = self.arguments(&common, *language, source, flags)?;
                let key = self.with_flag_files(scanner.key(&args, source)?, &args)?;
                let run = || {
                    let done = scanner.scan(key, &args, source)?;
                    self.scans.fetch_add(1, Ordering::Relaxed);
                    Ok(done)
                };
                // One that was wrong is made again, and the new one is then found first.
                let distrusted = self.distrusted.lock().unwrap().contains(source.as_str());
                let known = || if distrusted { None } else { scanner.known(key, &args) };
                Ok(match self.once(key, &["scan", source], SMALL, known, run)? {
                    Turn::Done(scan) => {
                        // It may be scanned for several sets of flags, and say the same each time.
                        self.show(Hash::of_bytes(scan.said.as_bytes()), &format!("scan {source}"), &scan.said);
                        *found[i].lock().unwrap() = Some(scan);
                        Turn::Done(())
                    }
                    Turn::Claimed => Turn::Claimed,
                    Turn::Full => Turn::Full,
                })
            };
            let one = |i: usize| {
                let done = if wanted[i].unit.broken { None } else { Some(one(i)) };
                match done {
                    Some(Err(e)) => self.go_on_without(e)?,
                    Some(done) => return done,
                    None => {}
                }
                let failed = Some(self.is_module_unit(&wanted[i].unit.source).unwrap_or(true));
                *found[i].lock().unwrap() = Some(Scan { failed, ..Scan::default() });
                Ok(Turn::Done(()))
            };
            let failures = schedule(&vec![vec![]; wanted.len()], self.options.jobs, false, one);
            match failures.into_iter().next() {
                Some(e) => Err(e),
                None => Ok(found.into_iter().map(|scan| scan.into_inner().unwrap().expect("it was scanned")).collect()),
            }
        };
        let nodes = graph::plan(toolchain.id, &resolved, &request.targets, &std, &mut scan_all, self.problems.as_ref())
            .map_err(|e| self.name_importer(e))?;
        let build = resolved.build.clone();
        Ok(Planned { build, toolchain, common, nodes, linker: None, resolved, wanted: request.targets.clone() })
    }

    /// Puts the C++ units of a library in batches of `size`, in their order and after those that have to stay by
    /// themselves. Each batch is a file that includes its sources.
    fn batch(&self, library: &str, units: Vec<Unit>, size: usize) -> Result<Vec<Unit>> {
        let (mut alone, mut together) = (Vec::new(), Vec::new());
        for unit in units {
            // A module's declaration has to come first in its file.
            let joins = unit.language == Language::Cxx && !unit.special && !unit.broken;
            let joins = joins
                && match self.is_module_unit(&unit.source) {
                    // Its scan will say what is wrong with it.
                    Err(_) if self.problems.is_some() => false,
                    is_module => !is_module?,
                };
            if joins { together.push(unit) } else { alone.push(unit) }
        }
        for (number, batch) in together.chunks(size).enumerate() {
            let text: String = batch.iter().map(|unit| format!("#include \"{}\"\n", unit.source)).collect();
            let hash = Hash::of_bytes(text.as_bytes()).to_string();
            let source = format!(".robin/gen/{}/{library}_unity_{number}.cpp", &hash[..16]);
            let path = self.ws.root.join(&source);
            if !std::fs::read(&path).is_ok_and(|there| there == text.as_bytes()) {
                self.files.forget(&source);
                let aside = self.ws.root.join(&self.scratch).join(self.cache.scratch_name());
                crate::cache::write_whole(&path, text.as_bytes(), &aside)?;
            }
            tidy::used(&path);
            // The sources are named from the root. It comes last, so that it hides no header.
            let mut unit = Unit { source, ..batch[0].clone() };
            unit.local_flags.push("-I.".into());
            alone.push(unit);
        }
        Ok(alone)
    }

    /// If `e` says that a batch imports something, says it of the source in it that does.
    fn name_importer(&self, e: Error) -> Error {
        let Some((batch, rest)) = e.0.split_once(" imports `").filter(|(source, _)| source.starts_with(".robin/gen/"))
        else {
            return e;
        };
        let read = |path: &str| std::fs::read_to_string(self.ws.root.join(path)).unwrap_or_default();
        let list = read(batch);
        let all: Vec<&str> = list.lines().filter_map(|l| l.strip_prefix("#include \"")?.strip_suffix('"')).collect();
        if all.is_empty() {
            return e;
        }
        let module = rest.split('`').next().unwrap_or_default();
        let mut named: Vec<&str> = all.iter().filter(|s| imports(&read(s), module)).copied().collect();
        if named.is_empty() {
            // It is in a header.
            named = all;
        }
        Error(format!("{} imports `{rest}", named.join(" or ")))
    }

    /// All that a compile or scan of `source` is given but the source itself, the BMIs and the outputs.
    fn arguments<'f>(
        &self,
        common: &Common,
        language: Language,
        source: &str,
        flags: impl Iterator<Item = &'f String>,
    ) -> Result<Vec<String>> {
        let mut args = common.all.clone();
        if language == Language::Cxx {
            args.extend(common.cxx.iter().cloned());
        }
        args.extend(flags.cloned());
        if language == Language::Cxx && self.is_module_unit(source)? {
            args.extend(common.module_unit.iter().cloned());
        }
        // `clang++` would take C for C++. The assembler has no use for many flags, and that is no reason to warn.
        let kind: &[&str] = match language {
            Language::Cxx => &[],
            Language::C => &["-x", "c"],
            Language::Asm => &["-Wno-unused-command-line-argument", "-x", "assembler"],
            Language::PreprocessedAsm => &["-Wno-unused-command-line-argument", "-x", "assembler-with-cpp"],
        };
        args.extend(kind.iter().map(|k| k.to_string()));
        Ok(args)
    }

    /// Whether the cache has these contents.
    fn has(&self, blob: Hash) -> bool {
        if self.verify.load(Ordering::Relaxed) { self.cache.verify(blob) } else { self.cache.has(blob) }
    }

    /// Fails if any of these files is no longer as this run hashed it, since then a result is not what its key says.
    fn check_unchanged<'p>(&self, paths: impl Iterator<Item = &'p String>) -> Result<()> {
        for path in paths {
            if !self.files.unchanged(path) {
                fail!("{path} changed during the build; build again");
            }
        }
        Ok(())
    }

    fn is_module_unit(&self, source: &str) -> Result<bool> {
        if let Some(known) = self.module_units.lock().unwrap().get(source) {
            return Ok(*known);
        }
        let bytes =
            std::fs::read(self.ws.root.join(source)).map_err(|e| Error(format!("cannot read {source}: {e}")))?;
        let answer = is_module_unit(&String::from_utf8_lossy(&bytes));
        self.module_units.lock().unwrap().insert(source.into(), answer);
        Ok(answer)
    }

    fn compile(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let scan = node.scan.as_ref().expect("every source is scanned");
        let mut modules: BTreeMap<String, Hash> = BTreeMap::new();
        for input in inputs {
            modules.extend(input.modules.iter().map(|(name, bmi)| (name.clone(), *bmi)));
        }
        let args = self.arguments(&plan.common, node.language, &node.subject, node.flags.iter())?;
        let bmi_only = node.action == Action::Bmi;
        let kind = if bmi_only { "bmi" } else { "compile" };

        let mut key = Key::new(&format!("{kind} 2"));
        key.add(plan.toolchain.id);
        key.add(&node.subject);
        key.add(args.len());
        args.iter().for_each(|a| key.add(a));
        key.add(modules.len());
        for (name, bmi) in &modules {
            key.add(name);
            key.add(bmi);
        }
        for (path, hash) in &scan.deps {
            key.add(path);
            key.add(hash);
        }
        let key = self.with_flag_files(key.finish(), &args)?;
        let what = format!("{kind} {}", node.subject);
        let known = || {
            let known = self.cache.get::<Compiled>(Kind::Actions, key);
            let known = known.filter(|c| c.object.iter().chain(&c.bmi).all(|blob| self.has(*blob)));
            known.inspect(|c| self.show(key, &what, &c.said))
        };
        let run = || {
            let (compiled, peak) = self.run_compile(plan, node, scan, args.clone(), &modules, bmi_only)?;
            self.show(key, &what, &compiled.said);
            self.cache.put(Kind::Actions, key, &compiled)?;
            self.note(kind, node);
            Ok((compiled, peak))
        };
        let about = [kind, &node.subject, &node.context.to_string()];
        let compiled = match self.once(key, &about, LARGE, known, run)? {
            Turn::Done(compiled) => compiled,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        if let (Some(name), Some(bmi)) = (&scan.provides, compiled.bmi) {
            modules.insert(name.clone(), bmi);
        }
        Ok(Turn::Done(Made { object: compiled.object, modules, ..Made::default() }))
    }

    fn run_compile(
        &self,
        plan: &Planned,
        node: &Node,
        scan: &Scan,
        mut args: Vec<String>,
        modules: &BTreeMap<String, Hash>,
        bmi_only: bool,
    ) -> Result<(Compiled, u64)> {
        for (name, bmi) in modules {
            self.place(*bmi, &bmi_path(*bmi))?;
            args.push(module_file(name, *bmi));
        }
        let aside = format!("{}/{}", self.scratch, self.cache.scratch_name());
        let (object, bmi, depfile) = (format!("{aside}.o"), format!("{aside}.pcm"), format!("{aside}.d"));
        let has_bmi = scan.provides.is_some();
        if has_bmi {
            args.extend(MODULE.map(String::from));
        }
        if bmi_only {
            args.extend(["--precompile-reduced-bmi", &node.subject, "-o", &bmi].map(String::from));
        } else {
            args.extend(["-c", &node.subject, "-o", &object].map(String::from));
            if has_bmi {
                args.extend(["-fmodules-reduced-bmi".to_string(), format!("-fmodule-output={bmi}")]);
            }
        }
        let lists_files = node.language != Language::Asm;
        if lists_files {
            args.extend(["-MD", "-MT", "x", "-MF", &depfile].map(String::from));
        }
        let program = plan.toolchain.clang.clone();
        let cmd = Cmd { program, args, cwd: self.ws.root.clone(), env: Default::default(), long: Long::File };
        let flag_files = self.flag_files(&cmd.args);
        let (done, said) = self.run(&cmd, &format!("{} {}", if bmi_only { "bmi" } else { "compile" }, node.subject))?;
        if lists_files {
            self.check_reads(&node.subject, &depfile, scan)?;
        }
        self.check_unchanged(scan.deps.iter().map(|(path, _)| path).chain(&flag_files))?;
        let keep = |path: &str| self.cache.put_file(&self.ws.root.join(path));
        let compiled = Compiled {
            object: if bmi_only { None } else { Some(keep(&object)?) },
            bmi: if has_bmi { Some(keep(&bmi)?) } else { None },
            said,
        };
        for file in [object, bmi, depfile] {
            let _ = std::fs::remove_file(self.ws.root.join(file));
        }
        Ok((compiled, done.peak_bytes))
    }

    /// What `toolchain::search_folders` says, asked once in a run. Builds often share their platform.
    fn search_folders(&self, toolchain: &Toolchain, flags: Vec<String>) -> Result<Vec<String>> {
        let key: Vec<String> = std::iter::once(toolchain.clang.display().to_string()).chain(flags).collect();
        let mut known = self.search_folders.lock().unwrap();
        if let Some(folders) = known.get(&key) {
            return Ok(folders.clone());
        }
        let folders = toolchain::search_folders(toolchain, &key[1..], &self.ws.root)?;
        known.insert(key, folders.clone());
        Ok(folders)
    }

    /// The files that `args` name outside of what clang lists in a depfile, such as a profile to optimise by. This
    /// goes by which files exist, since clang has too many flags to know them all; one too many does no harm.
    fn flag_files(&self, args: &[String]) -> Vec<String> {
        let find = |arg: &String| -> Vec<String> {
            let for_linker = arg.strip_prefix("-Wl,");
            // `-DX=file` is only text, and `-Wx=y` takes no files.
            let is_text = ["-D", "-U", "-W", "-fmodule-file=", "-fmodule-output="].iter().any(|f| arg.starts_with(f));
            if is_text && for_linker.is_none() {
                return vec![];
            }
            let parts = for_linker.map_or(vec![arg.as_str()], |flags| flags.split(',').collect());
            let file = |part: &str| {
                // `-fflag=file` and `-fflag=list=file`, or the file alone after its flag.
                let ends = part.match_indices('=').map(|(at, _)| &part[at + 1..]);
                let mut names = ends.chain((!part.starts_with('-')).then_some(part)).filter(|n| !n.is_empty());
                names.find_map(|name| {
                    // `-fprofile-use=` also takes the folder.
                    let inside = format!("{name}/default.profdata");
                    let is_file = |path: &&str| self.ws.root.join(path).is_file();
                    [name, &inside].into_iter().find(is_file).map(String::from)
                })
            };
            parts.into_iter().filter_map(file).collect()
        };
        let mut known = self.flag_files.lock().unwrap();
        args.iter().flat_map(|arg| known.entry(arg.clone()).or_insert_with(|| find(arg)).clone()).collect()
    }

    /// `key`, with the contents of the files that `args` name.
    fn with_flag_files(&self, key: Hash, args: &[String]) -> Result<Hash> {
        let files = self.flag_files(args);
        if files.is_empty() {
            return Ok(key);
        }
        let mut full = Key::new("files");
        full.add(key);
        for file in &files {
            full.add(self.files.hash(file)?);
        }
        Ok(full.finish())
    }

    /// Shows what an action said, whether it ran or its result was stored. Once in a run.
    fn show(&self, key: Hash, what: &str, said: &str) {
        if !said.is_empty() && self.shown.lock().unwrap().insert(key) {
            progress::say(&format!("{what}:\n{said}"));
        }
    }

    /// Runs `cmd`, and makes an error of its failure that shows what was run and what it said. Also returns what it
    /// said if it did not fail.
    fn run(&self, cmd: &Cmd, what: &str) -> Result<(Done, String)> {
        let line = || format!("{} {}", cmd.program.display(), cmd.args.join(" "));
        if self.options.verbose {
            progress::say(&line());
        }
        let done = run(cmd, &self.ws.root.join(&self.scratch))?;
        let said = String::from_utf8_lossy(&done.stderr);
        if !done.ok {
            let out = String::from_utf8_lossy(&done.stdout);
            fail!("{what} failed ({}):\n{}\n{out}{}", done.status, line(), said.trim_end());
        }
        let said = said.trim_end().to_string();
        Ok((done, said))
    }

    /// The key was made from the files the scan read, so a compile that read any other has no right to it.
    fn check_reads(&self, source: &str, depfile: &str, scan: &Scan) -> Result<()> {
        let listed = std::fs::read_to_string(self.ws.root.join(depfile))
            .map_err(|e| Error(format!("the compile of {source} listed no files: {e}")))?;
        let known: HashSet<String> = scan.deps.iter().map(|(path, _)| files::normal(path)).collect();
        let real = |path: &str| std::fs::canonicalize(self.ws.root.join(path)).ok();
        for path in parse_depfile(&listed) {
            if known.contains(&files::normal(&path)) || path.ends_with(".pcm") {
                continue;
            }
            let read = real(&path);
            if !scan.deps.iter().any(|(p, _)| real(p) == read) {
                // If the new scan misses it too, a third would not help.
                if self.distrusted.lock().unwrap().insert(source.into()) {
                    self.lost.store(true, Ordering::Relaxed);
                }
                fail!("{source}: the compiler read {path}, which the scan did not; the result was not kept");
            }
        }
        Ok(())
    }

    fn place(&self, blob: Hash, path: &str) -> Result<()> {
        if self.files.hash(path).is_ok_and(|there| there == blob) {
            tidy::used(&self.ws.root.join(path));
            return Ok(());
        }
        self.files.forget(path);
        self.copy_out(blob, &self.ws.root.join(path))
    }

    /// The path of an output of `target`, which goes on record.
    fn output(&self, build: &str, file: &str, target: &str) -> String {
        let mut placed = self.placed.lock().unwrap();
        placed.entry(build.into()).or_default().insert(file.into(), target.into());
        output_path(build, file)
    }

    fn copy_out(&self, blob: Hash, to: &Path) -> Result<()> {
        if !self.cache.copy_out(blob, to, &self.ws.root.join(&self.scratch))? {
            self.lost.store(true, Ordering::Relaxed);
            fail!("the cache has lost the contents of {}; build again", to.display());
        }
        Ok(())
    }

    fn archive(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let mut members: Vec<(String, Hash)> = Vec::new();
        for (dep, input) in node.deps.iter().zip(inputs) {
            let object = input.object.expect("an archive's inputs are objects");
            let source = &plan.nodes[*dep].subject;
            let mut name = format!("{}.o", member(source));
            while members.iter().any(|(n, _)| *n == name) {
                name = format!("_{name}");
            }
            members.push((name, object));
        }
        let mut key = Key::new("archive 1");
        key.add(plan.toolchain.id);
        for (name, object) in &members {
            key.add(name);
            key.add(object);
        }
        let key = key.finish();
        let known = || self.cache.get::<Hash>(Kind::Actions, key).filter(|blob| self.has(*blob));
        let run = || {
            let folder = format!("{}/{}", self.scratch, self.cache.scratch_name());
            for (name, object) in &members {
                self.copy_out(*object, &self.ws.root.join(&folder).join(name))?;
            }
            // `q` adds without looking for members to replace, and `D` leaves out times and owners.
            let mut args = vec!["qcsD".to_string(), "out.a".into()];
            args.extend(members.iter().map(|(name, _)| name.clone()));
            let program = plan.toolchain.ar.clone();
            // On Windows, it would otherwise read the file by the rules there.
            let long = Long::FileAfter("--rsp-quoting=posix");
            let cmd = Cmd { program, args, cwd: self.ws.root.join(&folder), env: Default::default(), long };
            let what = format!("archive {}", node.subject);
            let (done, said) = self.run(&cmd, &what)?;
            self.show(key, &what, &said);
            let archive = self.cache.put_file(&self.ws.root.join(&folder).join("out.a"))?;
            let _ = std::fs::remove_dir_all(self.ws.root.join(&folder));
            self.cache.put(Kind::Actions, key, &archive)?;
            self.note("archive", node);
            Ok((archive, done.peak_bytes))
        };
        let archive = match self.once(key, &["archive", &node.subject], SMALL, known, run)? {
            Turn::Done(archive) => archive,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        // One that is only linked into something wanted stays in the cache.
        if plan.wanted.is_empty() || plan.wanted.contains(&node.subject) {
            let name = &node.subject;
            let file = &plan.resolved.library(name).output;
            self.place(archive, &self.output(&plan.build, file, name))?;
        }
        Ok(Turn::Done(Made { archive: Some(archive), ..Made::default() }))
    }

    /// What was made under `key` when the files found along the way were as they are now.
    fn recorded(&self, key: Hash, what: &str) -> Option<Generated> {
        let records: Vec<Generated> = self.cache.get(Kind::Actions, key)?;
        let holds = |g: &Generated| {
            g.deps.iter().all(|(path, hash)| self.files.hash(path).is_ok_and(|now| now == *hash))
                && !g.absent.iter().any(|path| self.ws.root.join(path).exists())
                && g.outputs.iter().all(|(_, blob)| self.has(*blob))
        };
        records.into_iter().find(holds).inspect(|g| self.show(key, what, &g.said))
    }

    fn record(&self, key: Hash, made: Generated) -> Result<()> {
        let mut records: Vec<Generated> = self.cache.get(Kind::Actions, key).unwrap_or_default();
        records.insert(0, made);
        records.truncate(16);
        self.cache.put(Kind::Actions, key, &records)
    }

    fn note(&self, kind: &'static str, node: &Node) {
        self.ran.lock().unwrap().push(Ran { kind, subject: node.subject.clone(), context: node.context });
    }
}

/// What makes clang take any file for a module's interface.
const MODULE: [&str; 2] = ["-x", "c++-module"];

/// Where clang can read a BMI. The path names its contents, so no other build ever changes it.
fn bmi_path(bmi: Hash) -> String {
    format!(".robin/bmi/{bmi}.pcm")
}

fn module_file(name: &str, bmi: Hash) -> String {
    format!("-fmodule-file={name}={}", bmi_path(bmi))
}

/// Where a file in a build's folder of outputs is.
fn output_path(build: &str, file: &str) -> String {
    format!(".robin/out/{build}/{file}")
}

/// An archive member's name: the source's path, so that files with the same name can be told apart.
fn member(source: &str) -> String {
    // Without the changing part of a generated file's path.
    let source = source.strip_prefix(".robin/fetch/").unwrap_or(source);
    let source = source.strip_prefix(".robin/gen/").and_then(|s| Some(s.split_once('/')?.1)).unwrap_or(source);
    source.replace(['/', ':'], "__")
}

fn uses_commands(library: &crate::resolve::Library) -> bool {
    let flags = library.units.iter().flat_map(|u| u.context_flags.iter().chain(&u.local_flags).chain([&u.source]));
    flags.chain(&library.link_flags).any(|text| text.contains('{'))
}

/// Flags that stand for others would hide those from Robin, which has to know them to tell modules apart.
fn refuse_indirect(flag: &str) -> Result<()> {
    if flag.starts_with('@') || flag.starts_with("--config") {
        fail!("the flag `{flag}` takes more flags from a file; list them in robin.toml instead");
    }
    Ok(())
}

struct Key(Vec<Vec<u8>>);

impl Key {
    fn new(kind: &str) -> Key {
        Key(vec![kind.into()])
    }
    fn add(&mut self, part: impl ToString) {
        self.0.push(part.to_string().into_bytes());
    }
    fn finish(self) -> Hash {
        Hash::of(&self.0.iter().map(|p| p.as_slice()).collect::<Vec<_>>())
    }
}

/// The commands one build has used so far, and the folders their outputs are in.
struct Commands<'a> {
    runner: &'a Runner<'a>,
    resolved: &'a Resolved,
    toolchain: &'a Toolchain,
    made: BTreeMap<String, String>,
    /// What went wrong with those that failed, if the run goes on without them.
    failed: BTreeMap<String, Error>,
}

impl Commands<'_> {
    /// Replaces `{command}` with the folder that command's outputs are in, running it if need be.
    fn fill(&mut self, text: &str) -> Result<String> {
        let names = RefCell::new(BTreeSet::new());
        expand(text, |name| {
            if self.resolved.commands.contains_key(name) {
                names.borrow_mut().insert(name.to_string());
            }
            Some(String::new())
        })?;
        for name in &names.into_inner() {
            self.folder(name)?;
        }
        expand(text, |name| Some(self.made.get(name).cloned().unwrap_or(format!("{{{name}}}"))))
    }

    fn folder(&mut self, name: &str) -> Result<String> {
        if let Some(e) = self.failed.get(name) {
            return Err(e.clone());
        }
        match self.made.get(name) {
            Some(folder) if !folder.is_empty() => return Ok(folder.clone()),
            Some(_) => fail!("command `{name}` needs its own outputs"),
            None => {}
        }
        self.made.insert(name.into(), String::new());
        let folder = self.run(name).map_err(|e| Error(format!("command `{name}`: {e}")));
        let folder = folder.inspect_err(|e| _ = self.failed.insert(name.into(), e.clone()))?;
        self.made.insert(name.into(), folder.clone());
        Ok(folder)
    }

    fn run(&mut self, name: &str) -> Result<String> {
        let command = &self.resolved.commands[name];
        let runner = self.runner;
        let mut args = Vec::new();
        for arg in &command.run {
            if arg == "{flags}" {
                args.extend(self.toolchain.base_flags.iter().chain(&self.resolved.platform_flags).cloned());
            } else {
                args.push(self.fill(arg)?);
            }
        }
        let mut inputs = Vec::new();
        for input in &command.inputs {
            let path = self.fill(input)?;
            inputs.push((path.clone(), runner.files.hash(&path)?));
        }

        // Tools count by content; the compiler by the toolchain's identity.
        let mut tools: BTreeMap<&str, PathBuf> = BTreeMap::new();
        for (tool, spec) in &runner.ws.tools {
            if args.iter().any(|a| a.contains(&format!("{{{tool}}}"))) {
                tools.insert(tool, find_tool(tool, &spec.find)?);
            }
        }
        let mut key = Key::new("command 3");
        key.add(name);
        key.add(args.len());
        args.iter().for_each(|a| key.add(a));
        command.outputs.iter().for_each(|o| key.add(o));
        key.add(command.depfile.as_deref().unwrap_or_default());
        for path in tools.values() {
            key.add(runner.files.hash(&path.display().to_string())?);
        }
        if args.iter().any(|a| a.contains("{clang}") || a.contains(".robin/tc/")) {
            key.add(self.toolchain.id);
            self.toolchain.base_flags.iter().for_each(|f| key.add(f));
        }
        for (path, hash) in &inputs {
            key.add(path);
            key.add(hash);
        }
        // A script, for one, may be named only there.
        let named = runner.flag_files(&args);
        let key = runner.with_flag_files(key.finish(), &args)?;

        if let Some(e) = runner.failed_commands.lock().unwrap().get(&key) {
            return Err(e.clone());
        }
        let what = format!("command {name}");
        let known = || runner.recorded(key, &what);
        let run = || {
            let mut tries = 0;
            let (record, peak) = loop {
                match self.generate(name, &args, &tools)? {
                    Some(done) => break done,
                    None if tries == 5 => fail!("the files it reads keep changing; build again"),
                    None => tries += 1,
                }
                std::thread::sleep(Duration::from_millis(30));
            };
            runner.check_unchanged(inputs.iter().map(|(path, _)| path).chain(&named))?;
            runner.show(key, &what, &record.said);
            runner.record(key, record.clone())?;
            let context = graph::context(self.toolchain.id, &[]);
            runner.ran.lock().unwrap().push(Ran { kind: "command", subject: name.into(), context });
            Ok((record, peak))
        };
        let record = loop {
            let turn = runner.once(key, &["command", name], LARGE, known, run);
            match turn.inspect_err(|e| _ = runner.failed_commands.lock().unwrap().insert(key, e.clone()))? {
                Turn::Done(record) => break record,
                Turn::Claimed | Turn::Full => std::thread::sleep(AGAIN),
            }
        };
        if runner.options.check_inputs {
            let declared = inputs.iter().map(|(path, _)| path).chain(&named);
            let read = declared.chain(record.deps.iter().map(|(path, _)| path)).cloned().collect();
            self.check_inputs(name, &args, &tools, read, &record.outputs)?;
        }
        let outputs = record.outputs;
        let mut id = Key::new("outputs");
        for (path, blob) in &outputs {
            id.add(path);
            id.add(blob);
        }
        let folder = format!(".robin/gen/{}", &id.finish().to_string()[..16]);
        for (path, blob) in &outputs {
            runner.place(*blob, &format!("{folder}/{path}"))?;
        }
        Ok(folder)
    }

    /// Runs the command again where there is nothing but the files that it is known to read.
    fn check_inputs(
        &self,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
        read: BTreeSet<String>,
        outputs: &[(String, Hash)],
    ) -> Result<()> {
        let root = &self.runner.ws.root;
        let alone = root.join(&self.runner.scratch).join(self.runner.cache.scratch_name());
        // What Robin itself puts there is named by its contents, or pinned.
        for folder in [".robin/tc", ".robin/gen", ".robin/fetch"].map(|f| (root.join(f), alone.join(f))) {
            if let Ok(target) = std::fs::canonicalize(&folder.0) {
                toolchain::make_link(&folder.1, &plain(target))?;
            }
        }
        for path in read.iter().filter(|p| !p.starts_with(".robin/") && Path::new(p).is_relative()) {
            let to = alone.join(path);
            std::fs::create_dir_all(to.parent().expect("it is in a folder"))
                .and_then(|()| std::fs::copy(root.join(path), &to))
                .map_err(|e| Error(format!("cannot copy {path} to check the inputs: {e}")))?;
        }
        let out = "out";
        let list = "list what it reads in `inputs`, or in a `depfile`";
        self.start(&alone, out, name, args, tools)
            .map_err(|e| Error(format!("it fails without the files it does not declare; {list}\n{e}")))?;
        for (output, blob) in outputs {
            let made = std::fs::read(alone.join(out).join(output)).ok();
            if made.is_none_or(|made| Hash::of_bytes(&made) != *blob) {
                fail!("{output} is not the same without the files it does not declare, or in every run; {list}");
            }
        }
        let _ = std::fs::remove_dir_all(&alone);
        Ok(())
    }

    /// Runs the command in the folder `root`, to put its outputs in `out` there.
    fn start(
        &self,
        root: &Path,
        out: &str,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
    ) -> Result<(Done, String)> {
        std::fs::create_dir_all(root.join(out)).map_err(|e| Error(format!("cannot create {out}: {e}")))?;
        let mut full = Vec::new();
        for arg in args {
            full.push(expand(arg, |n| match n {
                "out" => Some(out.into()),
                "clang" => Some(self.toolchain.clang.display().to_string()),
                n => tools.get(n).map(|path| path.display().to_string()),
            })?);
        }
        if full.is_empty() {
            fail!("`run` is empty");
        }
        let program = PathBuf::from(full.remove(0));
        let long = if program == self.toolchain.clang { Long::File } else { Long::Direct };
        let cmd = Cmd { program, args: full, cwd: root.into(), env: Default::default(), long };
        self.runner.run(&cmd, &format!("command {name}"))
    }

    /// Runs the command. None if a file it read changed at the time.
    fn generate(
        &self,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
    ) -> Result<Option<(Generated, u64)>> {
        let runner = self.runner;
        let command = &self.resolved.commands[name];
        let root = &runner.ws.root;
        let out = format!("{}/{}", runner.scratch, runner.cache.scratch_name());
        let start = SystemTime::now();
        let (done, said) = self.start(root, &out, name, args, tools)?;

        let mut deps = Vec::new();
        if let Some(depfile) = &command.depfile {
            let text = std::fs::read_to_string(root.join(&out).join(depfile))
                .map_err(|e| Error(format!("it did not write its depfile {depfile}: {e}")))?;
            for path in parse_depfile(&text) {
                let path = files::normal(&within(root, &path));
                if !path.starts_with(&out) {
                    let Some(hash) = runner.files.hash_read(&path, start)? else {
                        runner.check_unchanged([&path].into_iter().filter(|p| runner.files.is_known(p)))?;
                        return Ok(None);
                    };
                    deps.push((path, hash));
                }
            }
        }
        let mut outputs = Vec::new();
        for output in &command.outputs {
            let path = root.join(&out).join(output);
            if !path.is_file() {
                fail!("it did not write its output {output}");
            }
            outputs.push((output.clone(), runner.cache.put_file(&path)?));
        }
        let _ = std::fs::remove_dir_all(root.join(&out));
        Ok(Some((Generated { deps, absent: vec![], outputs, said }, done.peak_bytes)))
    }
}

/// `path` relative to the root if it is an absolute path inside it, so that records hold in every checkout.
fn within(root: &Path, path: &str) -> String {
    match Path::new(path).strip_prefix(root) {
        Ok(inside) => inside.display().to_string().replace('\\', "/"),
        Err(_) => path.into(),
    }
}

pub(crate) fn find_tool(tool: &str, names: &[String]) -> Result<PathBuf> {
    if let Some(found) = names.iter().find_map(|name| find_program(name)) {
        return Ok(found);
    }
    fail!("no program for `{{{tool}}}` on PATH (looked for {})", names.join(", "))
}

struct Queue {
    waiting: Vec<usize>,
    ready: BTreeSet<usize>,
    /// Those someone else has or that there is no room for, and when to try them again.
    later: VecDeque<(Instant, usize)>,
    running: usize,
    failures: Vec<(usize, Error)>,
}

/// Runs `f` for each node once all of its `deps` are done, trying again those that are not to be had yet. Returns the
/// failures in the order of their nodes; without `keep_going`, nothing starts after the first.
pub(crate) fn schedule(
    deps: &[Vec<usize>],
    jobs: usize,
    keep_going: bool,
    f: impl Fn(usize) -> Result<Turn<()>> + Sync,
) -> Vec<Error> {
    let mut users = vec![Vec::new(); deps.len()];
    for (node, deps) in deps.iter().enumerate() {
        deps.iter().for_each(|d| users[*d].push(node));
    }
    let waiting: Vec<usize> = deps.iter().map(|d| d.len()).collect();
    let ready = (0..deps.len()).filter(|n| waiting[*n] == 0).collect();
    let queue = Mutex::new(Queue { waiting, ready, later: VecDeque::new(), running: 0, failures: Vec::new() });
    let changed = Condvar::new();
    progress::begin(deps.len());
    // Whatever `f` was at stays as it is, and is only looked at if that is no error either.
    let f = |node| {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(node)));
        done.unwrap_or_else(|panic| {
            let text = panic.downcast_ref::<String>().map(String::as_str).or(panic.downcast_ref::<&str>().copied());
            fail!("this is a fault in Robin itself: {}", text.unwrap_or("it stopped at once"));
        })
    };
    let work = || {
        let mut q = queue.lock().unwrap();
        loop {
            let stop = !q.failures.is_empty() && !keep_going;
            if stop {
                q.ready.clear();
                q.later.clear();
            }
            while q.later.front().is_some_and(|(when, _)| *when <= Instant::now()) {
                let (_, node) = q.later.pop_front().expect("just seen");
                q.ready.insert(node);
            }
            let Some(node) = q.ready.pop_first() else {
                if q.running == 0 && q.later.is_empty() {
                    changed.notify_all();
                    return;
                }
                q = if q.later.is_empty() {
                    changed.wait(q).unwrap()
                } else {
                    changed.wait_timeout(q, AGAIN).unwrap().0
                };
                continue;
            };
            q.running += 1;
            drop(q);
            let result = f(node);
            q = queue.lock().unwrap();
            q.running -= 1;
            match result {
                Ok(Turn::Done(())) => {
                    progress::done_one();
                    for user in &users[node] {
                        q.waiting[*user] -= 1;
                        if q.waiting[*user] == 0 {
                            q.ready.insert(*user);
                        }
                    }
                    changed.notify_all();
                }
                Ok(Turn::Claimed) => q.later.push_back((Instant::now() + AGAIN, node)),
                Ok(Turn::Full) => {
                    q.later.push_back((Instant::now() + AGAIN, node));
                    // Other work would most likely find no room either.
                    q = changed.wait_timeout(q, AGAIN).unwrap().0;
                }
                Err(e) => {
                    q.failures.push((node, e));
                    changed.notify_all();
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..jobs.min(deps.len()) {
            scope.spawn(work);
        }
    });
    let mut failures = queue.into_inner().unwrap().failures;
    failures.sort_by_key(|(node, _)| *node);
    failures.into_iter().map(|(_, e)| e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often work is done that finds the cache damaged the first `losses` times, and whether it ends well.
    fn done(losses: usize) -> (usize, bool) {
        let (lost, verify, count) = (AtomicBool::new(false), AtomicBool::new(false), AtomicUsize::new(0));
        let good = until_kept(&lost, &verify, || {
            let before = count.fetch_add(1, Ordering::Relaxed);
            assert_eq!(verify.load(Ordering::Relaxed), before > 0);
            lost.store(before < losses, Ordering::Relaxed);
            before >= losses
        });
        (count.into_inner(), good)
    }

    #[test]
    fn what_the_cache_loses_is_made_again_a_few_times() {
        assert_eq!(done(0), (1, true));
        assert_eq!(done(2), (3, true));
        assert_eq!(done(9), (4, false));
    }

    #[test]
    fn a_worker_that_panics_is_a_failure() {
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let work = |node| if node == 0 { panic!("oh dear") } else { Ok(Turn::Done(())) };
            let _ = tell.send(schedule(&[vec![], vec![0], vec![]], 2, true, work));
        });
        let failures = told.recv_timeout(Duration::from_secs(10)).expect("it ends");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].0.contains("oh dear"), "{}", failures[0]);
    }
}
