//! Runs a build: commands, scans, compiles and archives, each only if the cache has no answer.
use crate::budget::{Budget, Claims, Limits, Slot};
use crate::cache::{Cache, Kind};
use crate::compiler::{AboutLink, Link, Linker};
use crate::files::{self, Files, Hash};
use crate::flags::refuse_indirect;
use crate::graph::{self, Action, Node, Wanted};
use crate::manifest::Workspace;
use crate::process::{Cmd, Done, Long, find_program, run};
use crate::resolve::{Language, Resolved, Unit, expand};
use crate::scan::{Scan, Scanner, has_import, imports, is_module_unit, parse_depfile};
use crate::schedule::{AGAIN, LARGE, SMALL, Turn, schedule};
use crate::toolchain::{self, Toolchain};
use crate::{Error, Result, fail, flags, layout, progress, std_provider, thin, tidy, trim, why};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod archive;
mod build_database;
mod cargo;
pub mod check;
mod commands;
pub mod compdb;
mod compile;
mod key;
mod link;
mod link_list;
mod plan;
mod product;
pub use product::clear_recorded;
pub mod query;

pub(crate) use commands::find_tool;
use key::Key;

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

/// Some of a build's targets.
pub struct Request {
    pub resolved: Resolved,
    pub targets: Vec<String>,
    /// What to make from them.
    pub products: Vec<String>,
}

/// The targets of a request for everything, which is all of the workspace's own.
pub fn everything(ws: &Workspace, resolved: &Resolved) -> Vec<String> {
    let own = resolved.libraries.iter().filter(|l| !ws.libraries[&l.name].fetched);
    own.map(|l| l.name.clone()).collect()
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
    product::clear(&ws.root, &cache, &requests)?;
    let tools = product::tools(ws, &requests);
    if let Some(Err(e)) = tools.values().find(|found| found.is_err()).filter(|_| !options.keep_going) {
        fail!("{e}");
    }
    let ((units, failures), mut report, placed) =
        session(ws, options, &cache, options.keep_going, |runner| runner.build(&requests, &tools))?;
    if failures.is_empty() {
        let is_wanted = |build: &str, path: &str, owner: &str| !ws.whole || tidy::is_wanted(ws, build, path, owner);
        tidy::outputs(&ws.root, &cache, placed, |build| ws.builds.contains_key(build), is_wanted);
        tidy::sweep(&ws.root, &cache);
        tidy::unlisted(&ws.root, &cache);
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
    let scratch = format!("{}/{}", layout::TMP, cache.scratch_name());
    let make = |path: &str| {
        std::fs::create_dir_all(ws.root.join(path)).map_err(|e| Error(format!("cannot create {path}: {e}")))
    };
    cache.sweep(&ws.root.join(layout::TMP));
    make(&scratch)?;
    let ignore = ws.root.join(layout::IGNORE);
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
        missing: Mutex::default(),
        looks: Mutex::default(),
        distrusted: Mutex::default(),
        failed_commands: Mutex::default(),
        shown: Mutex::default(),
        flag_files: Mutex::default(),
        hidden_files: Mutex::default(),
        checked_compiles: Mutex::default(),
        search_folders: Mutex::default(),
        programs: Mutex::default(),
        lists: Mutex::default(),
        placed: Mutex::default(),
        cargo_ready: Mutex::default(),
        journal: why::Journal::new(&ws.root, cache),
    };
    let done = until_kept(&runner.lost, &runner.verify, || work(&runner));
    progress::begin(0);
    // Without it, only some reasons are missing.
    let _ = runner.journal.save(&ws.root.join(&runner.scratch).join("why"));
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
    /// The imports of modules whose library is not listed.
    missing: Mutex<BTreeSet<graph::Missing>>,
    looks: Mutex<HashMap<String, Look>>,
    /// Sources whose stored scans missed a file that the compiler read.
    distrusted: Mutex<HashSet<String>>,
    /// The commands that failed in this attempt. Several builds may use one.
    failed_commands: Mutex<HashMap<Hash, Error>>,
    /// The results whose messages this run has shown.
    shown: Mutex<HashSet<Hash>>,
    /// The file that each flag names, if it names one.
    flag_files: Mutex<HashMap<String, Option<String>>>,
    /// The files that only a compiler can find, by the toolchain and all arguments.
    hidden_files: Mutex<HashMap<Vec<String>, Vec<String>>>,
    /// The arguments with which `Toolchain::check_compile` has passed, after the toolchain.
    checked_compiles: Mutex<HashSet<Vec<String>>>,
    /// The folders a compiler searches, by its path and flags.
    search_folders: Mutex<HashMap<Vec<String>, Vec<String>>>,
    programs: Mutex<BTreeMap<(String, String), String>>,
    /// What this run's link lists say, by build and name.
    lists: Mutex<HashMap<(String, String), Hash>>,
    placed: Mutex<AllPlaced>,
    /// The folders in which this run has seen to it that Cargo's toolchain is installed.
    cargo_ready: Mutex<HashSet<String>>,
    journal: why::Journal<'a>,
}

/// The user's own settings, for programs that go by them.
fn users_environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// One build, ready to run.
struct Planned {
    build: String,
    toolchain: Toolchain,
    common: Common,
    nodes: Vec<Node>,
    /// By target, what the compiler says of its link.
    links: BTreeMap<String, AboutLink>,
    /// By name, those that the links need.
    linkers: BTreeMap<String, Linker>,
    resolved: Resolved,
    /// The targets and the products asked for.
    wanted: Vec<String>,
    products: Vec<String>,
}

impl Planned {
    /// The flags for linking `target`: the build's, its own and those of what it is linked with.
    fn link_flags(&self, target: &str) -> Vec<String> {
        let parts = std::iter::once(self.resolved.library(target)).chain(self.resolved.linked(target));
        self.resolved.link_flags.iter().chain(parts.flat_map(|p| &p.link_flags)).cloned().collect()
    }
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

/// What the text of a source shows without a scan.
#[derive(Clone, Copy)]
struct Look {
    is_module_unit: bool,
    has_import: bool,
}

/// What an action leaves for those that depend on it.
#[derive(Default, Clone)]
struct Made {
    object: Option<Hash>,
    archive: Option<Hash>,
    /// If the archive is thin, the name and the contents of each object that it names.
    members: Arc<Vec<(String, Hash)>>,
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

impl Runner<'_> {
    fn build(&self, requests: &[Request], tools: &product::AllTools) -> Result<(usize, Vec<String>)> {
        self.forget_problems();
        for e in tools.values().filter_map(|found| found.as_ref().err()) {
            self.go_on_without(Error(e.clone()))?;
        }
        let mut plans = Vec::new();
        for request in requests {
            let ready = || -> Result<Planned> {
                let mut plan = self.plan(request)?;
                self.prepare_links(&mut plan)?;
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
        let is_made: Vec<AtomicBool> = all.iter().map(|_| AtomicBool::new(false)).collect();
        let mut failures = schedule(&deps, self.options.jobs, self.options.keep_going, |i| {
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
                    is_made[i].store(true, Ordering::Relaxed);
                    Turn::Done(())
                }
                Turn::Claimed => Turn::Claimed,
                Turn::Full => Turn::Full,
            })
        });
        // If something was lost, all of this is done again.
        if (failures.is_empty() || self.options.keep_going) && !self.lost.load(Ordering::Relaxed) {
            let mut products: Vec<(&Planned, &String, &product::Tools)> = Vec::new();
            for plan in &plans {
                let failed = |i: &usize| std::ptr::eq(all[*i].0, plan) && !is_made[*i].load(Ordering::Relaxed);
                let failed: HashSet<&str> = (0..all.len()).filter(failed).map(|i| all[i].1.subject.as_str()).collect();
                for name in &plan.products {
                    let names = plan.resolved.products[name].names();
                    let found = tools.get(&(plan.build.clone(), name.clone()));
                    if let Some(Ok(tools)) = found.filter(|_| !names.iter().any(|need| failed.contains(need.as_str())))
                    {
                        products.push((plan, name, tools));
                    }
                }
            }
            if !products.is_empty() {
                let none = vec![vec![]; products.len()];
                failures.extend(schedule(&none, self.options.jobs, self.options.keep_going, |i| {
                    let (plan, name, tools) = products[i];
                    self.product(plan, name, tools)
                }));
            }
        }
        Ok((units, self.all_problems(failures)))
    }

    /// Cores for a program that can use several, if there are any to spare, beside the one it has.
    fn spare_cores(&self) -> Result<Vec<Slot<'_>>> {
        let most = (self.budget.cores() / 2).min(self.options.jobs);
        let mut more = Vec::new();
        while more.len() + 1 < most {
            let Some(slot) = self.budget.try_take(SMALL)? else { break };
            more.push(slot);
        }
        Ok(more)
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
        self.missing.lock().unwrap().clear();
        self.failed_commands.lock().unwrap().clear();
    }

    /// What was noted, and then `failures`.
    fn all_problems(&self, failures: Vec<Error>) -> Vec<String> {
        let noted = self.problems.as_ref().map(|problems| std::mem::take(&mut *problems.lock().unwrap()));
        let noted = noted.unwrap_or_default().into_iter().map(Error);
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

    /// All that a compile or scan of `source` is given but the source itself, the BMIs and the outputs.
    fn arguments<'f>(
        &self,
        toolchain: &Toolchain,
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
        if language == Language::Cxx && self.look(source)?.is_module_unit {
            args.extend(common.module_unit.iter().cloned());
        }
        let args = toolchain.arguments(language, args);
        if toolchain.is_compile_in_doubt(language, &args) {
            let key: Vec<String> = std::iter::once(&toolchain.name).chain(&args).cloned().collect();
            let mut checked = self.checked_compiles.lock().unwrap();
            if !checked.contains(&key) {
                // The check goes by the text of these, which is not to change after it.
                for path in self.flag_files(toolchain, &args)? {
                    self.files.hash(&path)?;
                }
                let aside = format!("{}/{}", self.scratch, self.cache.scratch_name());
                toolchain.check_compile(language, &args, source, &aside, &self.ws.root)?;
                checked.insert(key);
            }
        }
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

    fn look(&self, source: &str) -> Result<Look> {
        if let Some(known) = self.looks.lock().unwrap().get(source) {
            return Ok(*known);
        }
        let bytes =
            std::fs::read(self.ws.root.join(source)).map_err(|e| Error(format!("cannot read {source}: {e}")))?;
        let text = String::from_utf8_lossy(&bytes);
        let look = Look { is_module_unit: is_module_unit(&text), has_import: has_import(&text) };
        self.looks.lock().unwrap().insert(source.into(), look);
        Ok(look)
    }

    /// What `Toolchain::search_folders` says, asked once in a run. Builds often share their platform.
    fn search_folders(&self, toolchain: &Toolchain, flags: Vec<String>) -> Result<Vec<String>> {
        let key: Vec<String> = std::iter::once(toolchain.cxx.display().to_string()).chain(flags).collect();
        let mut known = self.search_folders.lock().unwrap();
        if let Some(folders) = known.get(&key) {
            return Ok(folders.clone());
        }
        let folders = toolchain.search_folders(&key[1..], &self.ws.root)?;
        known.insert(key, folders.clone());
        Ok(folders)
    }

    /// The files that `args`, which are for a compiler or a linker, have it read.
    fn flag_files(&self, toolchain: &Toolchain, args: &[String]) -> Result<Vec<String>> {
        let mut found = self.named_files(flags::may_read(args));
        found.extend(self.hidden_files(toolchain, args)?);
        Ok(found)
    }

    /// Those files that only the compiler can find. Any of `args` can say where it looks, so they have to be all that
    /// it gets, but without what is another for each source: it is asked once for the same ones.
    fn hidden_files(&self, toolchain: &Toolchain, args: &[String]) -> Result<Vec<String>> {
        if !toolchain.names_hidden_files(args) {
            return Ok(vec![]);
        }
        let key: Vec<String> = std::iter::once(&toolchain.name).chain(args).cloned().collect();
        let mut known = self.hidden_files.lock().unwrap();
        if let Some(files) = known.get(&key) {
            return Ok(files.clone());
        }
        let files = toolchain.hidden_files(&key[1..], &self.ws.root, &self.ws.root.join(&self.scratch))?;
        known.insert(key, files.clone());
        Ok(files)
    }

    /// The files that `parts` name.
    fn named_files<'p>(&self, parts: impl IntoIterator<Item = &'p str>) -> Vec<String> {
        let find = |part: &str| -> Option<String> {
            // `-fflag=file` and `-fflag=list=file`, `-Tfile`, `@file`, or the file alone after its flag.
            let ends = part.match_indices('=').map(|(at, _)| &part[at + 1..]);
            let whole = part.strip_prefix("-T").or(part.strip_prefix('@')).or((!part.starts_with('-')).then_some(part));
            ends.chain(whole).filter(|name| !name.is_empty()).find_map(|name| {
                // `-fprofile-use=` also takes the folder.
                let inside = format!("{name}/default.profdata");
                let is_file = |path: &&str| self.ws.root.join(path).is_file();
                [name, &inside].into_iter().find(is_file).map(String::from)
            })
        };
        let mut known = self.flag_files.lock().unwrap();
        let file = |part: &str| match known.get(part) {
            Some(file) => file.clone(),
            None => known.entry(part.into()).or_insert(find(part)).clone(),
        };
        parts.into_iter().filter_map(file).collect()
    }

    /// `key`, with the contents of the files that `args` name.
    fn with_flag_files(&self, toolchain: &Toolchain, key: Hash, args: &[String]) -> Result<Hash> {
        self.with_files(key, &self.flag_files(toolchain, args)?)
    }

    /// `key`, with the contents of `files`.
    fn with_files(&self, key: Hash, files: &[String]) -> Result<Hash> {
        if files.is_empty() {
            return Ok(key);
        }
        let mut full = Key::new("files");
        full.add(key);
        for file in files {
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

    fn place(&self, blob: Hash, path: &str) -> Result<()> {
        if self.files.hash(path).is_ok_and(|there| there == blob) {
            layout::used(&self.ws.root.join(path));
            return Ok(());
        }
        self.files.forget(path);
        self.copy_out(blob, &self.ws.root.join(path))
    }

    /// Like `place`, for what goes once no link list names it.
    fn place_listed(&self, blob: Hash, path: &str) -> Result<()> {
        let _kept = tidy::keep(&self.claims, &self.ws.root.join(path))?;
        self.place(blob, path)
    }

    /// Puts the archive of `made` at `path`, and all that it names, if it is thin, where it says.
    fn place_archive(&self, made: &Made, path: &str) -> Result<()> {
        for (name, object) in made.members.iter() {
            self.place_listed(*object, &layout::listed(object, name))?;
        }
        self.place_listed(made.archive.expect("whoever asks has one"), path)
    }

    /// The path of an output of `target`, which goes on record.
    fn output(&self, build: &str, file: &str, target: &str) -> String {
        let mut placed = self.placed.lock().unwrap();
        placed.entry(build.into()).or_default().insert(file.into(), target.into());
        layout::output(build, file)
    }

    fn copy_out(&self, blob: Hash, to: &Path) -> Result<()> {
        if !self.cache.copy_out(blob, to, &self.ws.root.join(&self.scratch))? {
            self.lost.store(true, Ordering::Relaxed);
            fail!("the cache has lost the contents of {}; build again", to.display());
        }
        Ok(())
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

    /// The action of `node`, for whoever asks why it was done.
    fn id(&self, plan: &Planned, kind: &'static str, node: &Node) -> why::Id {
        // A module's BMI may be made with several sets of flags.
        let more = if node.action == Action::Bmi { node.context.to_string() } else { String::new() };
        let subject = layout::own_name(&node.subject).into();
        why::Id { build: plan.build.clone(), kind, subject, target: node.library.clone(), more }
    }

    /// Notes that `id` is about to be made from `parts`.
    fn begin(&self, id: &why::Id, parts: &why::Parts) {
        self.journal.begin(id, parts, |path| self.files.hash(path).ok());
    }

    fn note(&self, kind: &'static str, node: &Node) {
        self.ran.lock().unwrap().push(Ran { kind, subject: node.subject.clone(), context: node.context });
    }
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
}
