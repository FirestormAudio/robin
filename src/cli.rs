//! The command line.
use crate::cache::Cache;
use crate::exec::{self, Options, Request, compdb, everything};
use crate::fetch::Fetcher;
use crate::{Error, Result, budget, fail, fix, graph, layout, manifest, process, resolve, scan, test, trim, why};
use clap::{Parser, Subcommand};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "robin", version, about = "A build system for C++23 and C++26 modules")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build targets in one or more builds
    Build(BuildArgs),
    /// Build one build's tests and run them
    Test(TestArgs),
    /// Look for mistakes in builds without compiling anything
    Check(CheckArgs),
    /// Print what a build consists of, as JSON
    Query(QueryArgs),
    /// Write compile_commands.json, for editors and other tools, and with Clang build the modules it needs
    Compdb(CompdbArgs),
    /// Say what the last run that did anything for a build did, and why
    Why(WhyArgs),
    /// List the builds and the options that they can be changed with
    List(ListArgs),
}

#[derive(clap::Args)]
struct BuildArgs {
    /// What to build: a build's name, or `build:target` for one of its targets
    #[arg(required = true, value_name = "BUILD[:TARGET]")]
    requests: Vec<String>,
    /// After a failure, finish the work that does not depend on it
    #[arg(short, long)]
    keep_going: bool,
    /// Run every command once more with only the files that it declares, to see whether it reads any other
    #[arg(long)]
    check_inputs: bool,
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(clap::Args)]
struct TestArgs {
    /// The build to test
    build: String,
    /// Run only the tests whose names contain one of these, or match it if it has a `*`, and those of a program with
    /// that name
    filters: Vec<String>,
    /// Run only the tests that have one of these labels
    #[arg(long, value_name = "LABEL")]
    label: Vec<String>,
    /// Leave out the tests that have one of these labels
    #[arg(long, value_name = "LABEL")]
    exclude_label: Vec<String>,
    /// After a failure to build something, build the rest and run the tests that this leaves
    #[arg(short, long)]
    keep_going: bool,
    /// Write the results to a JUnit XML file
    #[arg(long, value_name = "FILE")]
    junit: Option<PathBuf>,
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(clap::Args)]
struct CheckArgs {
    /// The builds to check [default: all that are for this system]
    builds: Vec<String>,
    /// Add the libraries that are missing in `deps` to the robin.toml files
    #[arg(long)]
    fix: bool,
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(clap::Args)]
struct QueryArgs {
    /// The build to describe
    build: String,
    /// Describe only these targets, and those they depend on
    targets: Vec<String>,
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(clap::Args)]
struct CompdbArgs {
    /// The build whose commands to write
    build: String,
    /// Replace only the commands of these sources, whose paths are absolute or relative to the workspace
    files: Vec<String>,
    /// The file to write [default: compile_commands.json in the workspace]
    #[arg(long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Also write build_database.json in the workspace, which says what each target is made of
    // Hidden until an editor can read the file. Then it is to be written always.
    #[arg(long, hide = true)]
    build_database: bool,
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(clap::Args)]
struct WhyArgs {
    /// The build to explain
    build: String,
    /// Only what was done to these targets, sources and commands
    names: Vec<String>,
    /// The workspace folder
    #[arg(short = 'C', value_name = "DIR", default_value = ".")]
    directory: PathBuf,
}

#[derive(clap::Args)]
struct ListArgs {
    /// The workspace folder
    #[arg(short = 'C', value_name = "DIR", default_value = ".")]
    directory: PathBuf,
}

#[derive(clap::Args)]
struct CommonArgs {
    /// The workspace folder
    #[arg(short = 'C', value_name = "DIR", default_value = ".")]
    directory: PathBuf,
    /// How many actions to run at once
    #[arg(short, value_name = "N")]
    jobs: Option<usize>,
    /// Read every file again rather than trust timestamps
    #[arg(long)]
    rehash: bool,
    /// Set an option for this run only
    #[arg(long = "option", value_name = "NAME=VALUE")]
    options: Vec<String>,
    /// Write what was done to a JSON file
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,
    /// Print each command that runs, and what every test says
    #[arg(short, long)]
    verbose: bool,
}

/// 0 is success, 1 a failed build, and 2 a mistake in the request or the manifests. 3 is for `compdb`, if it wrote its
/// file although some code does not compile.
pub fn main() -> ExitCode {
    // First, while there is only one thread.
    crate::process::guard();
    let command = Cli::parse().command;
    // What it leaves behind is a dead run's, which the next one clears.
    let stop = ctrlc::set_handler(|| {
        crate::process::kill_all();
        crate::progress::begin(0);
        eprintln!("stopped");
        std::process::exit(130);
    });
    if let Err(e) = stop {
        eprintln!("warning: cannot handle Ctrl-C: {e}");
    }
    let (directory, is_quiet) = match &command {
        Command::Build(BuildArgs { common, .. })
        | Command::Test(TestArgs { common, .. })
        | Command::Check(CheckArgs { common, .. })
        | Command::Query(QueryArgs { common, .. })
        | Command::Compdb(CompdbArgs { common, .. }) => (&common.directory, !common.verbose),
        Command::Why(WhyArgs { directory, .. }) | Command::List(ListArgs { directory }) => (directory, false),
    };
    if is_quiet {
        crate::progress::start();
    }
    let done = match &command {
        Command::Build(args) => build(args).map(|good| if good { 0 } else { 1 }),
        Command::Test(args) => test(args).map(|good| if good { 0 } else { 1 }),
        Command::Check(args) => check(args).map(|good| if good { 0 } else { 1 }),
        Command::Query(args) => query(args).map(|()| 0),
        Command::Compdb(args) => compdb(args).map(|good| if good { 0 } else { 3 }),
        Command::Why(args) => explain(args).map(|()| 0).map_err(mistake),
        Command::List(args) => list(args).map(|()| 0).map_err(mistake),
    };
    match done {
        Ok(code) => ExitCode::from(code),
        Err((e, code)) => {
            eprintln!("error: {e}");
            if let Some(root) = manifest::around(directory).filter(|_| code == 2) {
                eprintln!("{} looks like the workspace; run robin there, or with -C", root.display());
            }
            ExitCode::from(code)
        }
    }
}

/// Whether all went well. An error comes with the exit code it calls for.
type Outcome<T> = std::result::Result<T, (Error, u8)>;

fn mistake(e: Error) -> (Error, u8) {
    (e, 2)
}

fn failure(e: Error) -> (Error, u8) {
    (e, 1)
}

fn build(args: &BuildArgs) -> Outcome<bool> {
    let targets = args.requests.iter().map(|r| Some(r.split_once(':')?.1.to_string())).collect();
    // A fetch may fail or be stopped, and then there is to be no old product either.
    let clear = |root: &Path, cache: &Cache| {
        args.requests.iter().try_for_each(|request| match request.split_once(':') {
            Some((build, name)) => exec::clear_recorded(root, cache, build, Some(name)),
            None => exec::clear_recorded(root, cache, request, None),
        })
    };
    let ws = load_instead(&args.common, targets, None, &clear)?;
    let requests = requests(args, &ws).map_err(mistake)?;
    if cfg!(windows)
        && let Some(name) = requests.iter().find_map(plugin)
    {
        let why = "Robin cannot link plugins on Windows, where it only cross-compiles";
        let hint = "to build everything else, name other targets, or keep it out of this build with `only`";
        return Err(mistake(Error(format!("`{name}`: {why}; {hint}"))));
    }
    let options =
        Options { check_inputs: args.check_inputs, ..options(&args.common, args.keep_going).map_err(mistake)? };
    let report = run(&args.common, &ws, requests, &options).map_err(failure)?;
    Ok(report.failures.is_empty())
}

/// A plugin that the request builds.
fn plugin(request: &Request) -> Option<&str> {
    let wanted = |l: &&resolve::Library| request.targets.contains(&l.name);
    let mut wanted = request.resolved.libraries.iter().filter(wanted);
    wanted.find(|l| l.kind == manifest::Kind::Plugin).map(|l| l.name.as_str())
}

fn test(args: &TestArgs) -> Outcome<bool> {
    if cfg!(windows) {
        return Err(mistake(Error("Robin cannot run tests on Windows, where it only cross-compiles".into())));
    }
    let ws = load(&args.common, None)?;
    let mut resolved =
        resolve::resolve(&ws, &args.build, &overrides(&args.common).map_err(mistake)?).map_err(mistake)?;
    let mut tests = std::mem::take(&mut resolved.tests);
    test::choose(&mut tests, &args.filters, &args.label, &args.exclude_label).map_err(mistake)?;
    // Each test runs an executable, which is built first, or a tool. It can name more of them in what it passes.
    let mut programs = BTreeMap::new();
    let mut targets = BTreeSet::new();
    for (name, test) in &tests {
        let passed = test.args.iter().chain(test.env.values()).flat_map(|text| resolve::names(text));
        for program in std::iter::once(test.run.clone()).chain(passed) {
            match ws.tools.get(&program) {
                None => _ = targets.insert(program),
                Some(tool) => {
                    let found = exec::find_tool(&program, &tool.find);
                    let found = found.map_err(|e| failure(Error(format!("{}: test `{name}`: {e}", test.file))))?;
                    programs.insert(program, found);
                }
            }
        }
    }
    let runs_built = tests.values().any(|test| targets.contains(&test.run));
    // Before the build, which may take long.
    let emulator = match resolved.emulator.split_first().filter(|_| runs_built) {
        None => None,
        Some((name, args)) => {
            // As a shell would look for it.
            let found = if name.contains('/') { Some(ws.root.join(name)) } else { process::find_program(name) };
            let Some(found) = found.filter(|file| file.is_file()) else {
                let platform = &resolved.platform;
                return Err(failure(Error(format!("platform `{platform}`: there is no emulator `{name}`"))));
            };
            Some((found, args.to_vec()))
        }
    };
    // Tests that only run tools need no build, and so no toolchain.
    let needs_build = targets.clone();
    let targets: Vec<String> = targets.into_iter().collect();
    let requests = if targets.is_empty() { vec![] } else { vec![Request { resolved, targets, products: vec![] }] };
    let options = options(&args.common, args.keep_going).map_err(mistake)?;
    let report = run(&args.common, &ws, requests, &options).map_err(failure)?;
    if !report.failures.is_empty() && !args.keep_going {
        return Ok(false);
    }
    let paths: BTreeMap<String, String> = {
        let tools = programs.iter().map(|(name, path)| (name.clone(), path.display().to_string()));
        tools.chain(report.programs.iter().map(|((_, name), path)| (name.clone(), path.clone()))).collect()
    };
    let mut unbuilt = BTreeMap::new();
    for (name, test) in &mut tests {
        let passed = test.args.iter().chain(test.env.values()).flat_map(|text| resolve::names(text));
        let mut needed = std::iter::once(test.run.clone()).chain(passed);
        if let Some(program) = needed.find(|program| needs_build.contains(program) && !paths.contains_key(program)) {
            unbuilt.insert(name.clone(), format!("`{program}` was not built"));
            continue;
        }
        for text in test.args.iter_mut().chain(test.env.values_mut()) {
            let filled = resolve::expand(text, |name| paths.get(name).cloned());
            *text = filled.map_err(|e| failure(Error(format!("{}: test `{name}`: {e}", test.file))))?;
        }
    }
    let programs = programs.into_iter().map(|(name, path)| (name, (path, vec![])));
    let built = report.programs.into_iter().map(|((_, name), path)| match &emulator {
        None => (name, (PathBuf::from(path), vec![])),
        Some((emulator, args)) => (name, (emulator.clone(), [&args[..], &[path]].concat())),
    });
    let programs = programs.chain(built).collect();
    let plan = test::Plan { build: &args.build, tests: &tests, programs: &programs, unbuilt: &unbuilt };
    let passed = test::run(&ws.root, &plan, &options, args.junit.as_deref()).map_err(failure)?;
    Ok(passed && report.failures.is_empty())
}

fn check(args: &CheckArgs) -> Outcome<bool> {
    let ws = load(&args.common, None)?;
    let known = |build: &&String| ws.builds.contains_key(*build);
    if let Some(unknown) = args.builds.iter().find(|build| !known(build)) {
        return Err(mistake(no_build(unknown, ws.builds.keys())));
    }
    let is_here = |build: &String| {
        let hosts = &ws.builds[build].hosts;
        hosts.is_empty() || hosts.iter().any(|host| host == std::env::consts::OS)
    };
    let (builds, others): (Vec<String>, Vec<String>) = match args.builds.is_empty() {
        true => ws.builds.keys().cloned().partition(is_here),
        false => (args.builds.iter().collect::<BTreeSet<_>>().into_iter().cloned().collect(), vec![]),
    };
    for build in &others {
        eprintln!("passed over `{build}`, which is for {}", ws.builds[build].hosts.join(" and "));
    }
    let overrides = overrides(&args.common).map_err(mistake)?;
    // Otherwise it would be a problem of each build.
    let is_right = |(name, value): (&String, &String)| ws.option(name)?.read(name, value).map(|_| ());
    overrides.iter().try_for_each(is_right).map_err(mistake)?;
    let options = options(&args.common, true).map_err(mistake)?;
    let look = |ws: &manifest::Workspace| exec::check::check(ws, &builds, &overrides, &options);
    let fix::Fixed { problems, report, refused } = match args.fix {
        true => {
            let load = |file: &str, text: &str| {
                let instead = Some((file, text));
                load_instead(&args.common, None, instead, &|_, _| Ok(())).map_err(|(e, _)| e)
            };
            fix::fix(ws, &overrides, look, load).map_err(failure)?
        }
        false => {
            let (problems, report) = look(&ws).map_err(failure)?;
            fix::Fixed { problems, report, refused: BTreeMap::new() }
        }
    };
    for problem in &problems {
        let builds = if problem.builds.len() == 1 { "build" } else { "builds" };
        eprintln!("error: {} ({builds} {})", problem.text, problem.builds.join(", "));
        let missing = problem.missing.as_ref().map(|m| (m.target.clone(), m.provider.clone()));
        if let Some(why) = missing.and_then(|missing| refused.get(&missing)) {
            eprintln!("  it cannot be added: {why}");
        }
    }
    write_report(&args.common, &report).map_err(failure)?;
    let seconds = report.ms as f64 / 1000.0;
    eprint!("checked {} in {seconds:.2} s", counted(builds.len(), "build"));
    match problems.len() {
        0 => eprintln!(),
        errors => eprintln!(": {}", counted(errors, "error")),
    }
    Ok(problems.is_empty())
}

fn query(args: &QueryArgs) -> Outcome<()> {
    let wanted = args.targets.iter().map(|t| Some(t.clone())).collect::<Option<BTreeSet<_>>>();
    let ws = load(&args.common, wanted.filter(|targets| !targets.is_empty()))?;
    check_targets(&ws, args.targets.iter()).map_err(mistake)?;
    let resolved = resolve::resolve(&ws, &args.build, &overrides(&args.common).map_err(mistake)?).map_err(mistake)?;
    let targets = if args.targets.is_empty() { everything(&ws, &resolved) } else { args.targets.clone() };
    args.targets.iter().try_for_each(|name| resolved.check_has(name)).map_err(mistake)?;
    let options = options(&args.common, false).map_err(mistake)?;
    let (document, report) =
        exec::query::query(&ws, &Request { resolved, targets, products: vec![] }, args.targets.is_empty(), &options)
            .map_err(failure)?;
    write_report(&args.common, &report).map_err(failure)?;
    let text = serde_json::to_string(&document).map_err(|e| failure(Error(e.to_string())))?;
    match writeln!(std::io::stdout(), "{text}") {
        // Whoever reads it has seen enough.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(failure(Error(format!("cannot print the result: {e}")))),
        Ok(()) => Ok(()),
    }
}

fn compdb(args: &CompdbArgs) -> Outcome<bool> {
    let ws = load(&args.common, None)?;
    let resolved = resolve::resolve(&ws, &args.build, &overrides(&args.common).map_err(mistake)?).map_err(mistake)?;
    let files = args.files.iter().map(|f| compdb::source(&ws.root, f)).collect::<Result<Vec<_>>>().map_err(mistake)?;
    let mut targets = if files.is_empty() { everything(&ws, &resolved) } else { vec![] };
    for file in &files {
        let has_it = |l: &&resolve::Library| l.units.iter().any(|u| u.source == *file);
        let users: Vec<String> = resolved.libraries.iter().filter(has_it).map(|l| l.name.clone()).collect();
        if users.is_empty() {
            return Err(mistake(Error(format!("no target has the source {file}"))));
        }
        // Those that import a module say which flags it is built with.
        if std::fs::read(ws.root.join(file)).is_ok_and(|t| scan::is_module_unit(&String::from_utf8_lossy(&t))) {
            let imports = |target: &String| {
                let reached = graph::reachable(&resolved, std::slice::from_ref(target));
                users.iter().any(|user| reached.contains(user.as_str()))
            };
            targets.extend(everything(&ws, &resolved).into_iter().filter(imports));
        }
        targets.extend(users);
    }
    let options = options(&args.common, true).map_err(mistake)?;
    let output = args.output.clone().unwrap_or(ws.root.join("compile_commands.json"));
    let request = Request { resolved, targets, products: vec![] };
    let database = args.build_database.then(|| ws.root.join("build_database.json"));
    let (count, report) =
        compdb::write(&ws, &request, &files, &output, database.as_deref(), &options).map_err(failure)?;
    report.failures.iter().for_each(|failure| eprintln!("{failure}\n"));
    write_report(&args.common, &report).map_err(failure)?;
    let seconds = report.ms as f64 / 1000.0;
    let also = database.map(|path| format!(" and the build database to {}", path.display())).unwrap_or_default();
    eprint!("wrote {count} commands to {}{also} in {seconds:.2} s", output.display());
    match report.failures.len() {
        0 => eprintln!(),
        errors => eprintln!(", with {}", counted(errors, "error")),
    }
    Ok(report.failures.is_empty())
}

fn explain(args: &WhyArgs) -> Result<()> {
    let root = manifest::open(&args.directory)?;
    let (builds, _) = manifest::choices(&root)?;
    let build = &args.build;
    if !builds.contains_key(build) {
        return Err(no_build(build, builds.keys()));
    }
    let Some(done) = why::last(&root, build) else {
        eprintln!("`{build}` has not been built here");
        return Ok(());
    };
    let names: Vec<String> = args.names.iter().map(|name| name.replace('\\', "/")).collect();
    let is_meant = |e: &&why::Entry| names.is_empty() || names.contains(&e.subject) || names.contains(&e.target);
    let mut text = String::new();
    for why::Entry { kind, subject, why, .. } in done.iter().filter(is_meant) {
        text.push_str(&format!("{kind} {subject}: {why}\n"));
    }
    if text.is_empty() {
        eprintln!("the last run that did anything for `{build}` did nothing of this");
    }
    print(&text)
}

fn no_build<'b>(build: &str, known: impl Iterator<Item = &'b String>) -> Error {
    let known = known.map(|name| name.as_str()).collect::<Vec<_>>().join(", ");
    Error(format!("there is no build `{build}` (there is {known})"))
}

fn list(args: &ListArgs) -> Result<()> {
    let (builds, options) = manifest::choices(&manifest::open(&args.directory)?)?;
    let width = builds.keys().chain(options.keys()).map(|name| name.chars().count()).max().unwrap_or(0);
    let mut text = "Builds\n".to_string();
    for (name, build) in &builds {
        let chosen = build.options.iter().map(|(option, value)| format!(", {option}={value}")).collect::<String>();
        let manifest::Build { platform, profile, .. } = build;
        text.push_str(&format!("  {name:width$}  platform {platform}, profile {profile}{chosen}\n"));
    }
    if !options.is_empty() {
        text.push_str("\nOptions\n");
    }
    for (name, option) in &options {
        let default = &option.default;
        let mark = |v: &String| if option.is(default, v) { format!("{v} (default)") } else { v.clone() };
        let kind = if matches!(default, manifest::Value::List(_)) { "a list" } else { "any text" };
        let values = match &option.values {
            Some(values) => values.iter().map(mark).collect::<Vec<_>>().join(", "),
            None if default.is_empty() => kind.into(),
            None => format!("{kind} (default: {default})"),
        };
        text.push_str(&format!("  {name:width$}  {values}\n"));
    }
    print(&text)
}

/// Prints `text`, unless whoever reads it has seen enough.
fn print(text: &str) -> Result<()> {
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => fail!("cannot print: {e}"),
        _ => Ok(()),
    }
}

fn check_targets<'t>(ws: &manifest::Workspace, mut targets: impl Iterator<Item = &'t String>) -> Result<()> {
    match targets.find(|t| !ws.libraries.contains_key(*t)) {
        Some(target) if ws.products.contains_key(target) => {
            fail!("`{target}` is a product, which only `robin build` takes")
        }
        Some(target) => fail!("there is no target `{target}`"),
        None => Ok(()),
    }
}

fn load(args: &CommonArgs, targets: Option<BTreeSet<String>>) -> Outcome<manifest::Workspace> {
    load_instead(args, targets, None, &|_, _| Ok(()))
}

/// Loads the workspace as if the robin.toml that `instead` names had the text there. Calls `before_fetch` before
/// anything is fetched that is not here yet.
fn load_instead(
    args: &CommonArgs,
    targets: Option<BTreeSet<String>>,
    instead: Option<(&str, &str)>,
    before_fetch: &dyn Fn(&Path, &Cache) -> Result<()>,
) -> Outcome<manifest::Workspace> {
    let root = manifest::open(&args.directory).map_err(mistake)?;
    let limit = cache_limit().map_err(mistake)?;
    let cache = Cache::open(&cache_folder().map_err(mistake)?).map_err(failure)?;
    // Here too, since a run may end before it builds anything.
    cache.sweep(&root.join(layout::TMP));
    let before = || before_fetch(&root, &cache);
    let fetcher = Fetcher::new(&root, &cache, args.rehash, &before);
    let (mut fetched, mut failed) = (false, false);
    let ws = manifest::load_with(&root, targets.as_ref(), instead, &mut |name, what| {
        fetched = true;
        fetcher.fetch(name, what).inspect_err(|_| failed = true)
    });
    if failed {
        // What it got is here, but cannot be put in its place.
        before().map_err(failure)?;
    }
    let ws = ws.map_err(|e| (e, if failed { 1 } else { 2 }))?;
    if fetched {
        fetcher.save().map_err(failure)?;
        trim::after_build(&cache, limit);
    }
    Ok(ws)
}

/// `ROBIN_CACHE_SIZE`, or else 20 GB.
fn cache_limit() -> Result<u64> {
    match std::env::var("ROBIN_CACHE_SIZE").ok().filter(|text| !text.is_empty()) {
        None => Ok(20 << 30),
        Some(text) => match budget::size(&text) {
            Some(bytes) => Ok(bytes),
            None => fail!("ROBIN_CACHE_SIZE must be a size such as 20G or 500M, not `{text}`"),
        },
    }
}

fn overrides(args: &CommonArgs) -> Result<BTreeMap<String, String>> {
    let mut options = BTreeMap::new();
    for option in &args.options {
        let Some((name, value)) = option.split_once('=') else {
            fail!("--option takes name=value, not `{option}`");
        };
        options.insert(name.to_string(), value.to_string());
    }
    Ok(options)
}

fn requests(args: &BuildArgs, ws: &manifest::Workspace) -> Result<Vec<Request>> {
    let options = overrides(&args.common)?;
    // Several targets of one build are one request; a build without a target means all of it.
    let mut builds: Vec<(&str, Vec<String>, bool)> = Vec::new();
    for request in &args.requests {
        let (build, target) = match request.split_once(':') {
            Some((build, target)) => (build, Some(target)),
            None => (request.as_str(), None),
        };
        let is_target = |name: &&str| !ws.products.contains_key(*name);
        check_targets(ws, target.filter(is_target).map(String::from).iter())?;
        let at = builds.iter().position(|(b, ..)| *b == build).unwrap_or_else(|| {
            builds.push((build, vec![], false));
            builds.len() - 1
        });
        match target {
            Some(target) => builds[at].1.push(target.into()),
            None => builds[at].2 = true,
        }
    }
    let mut requests = Vec::new();
    for (build, targets, all) in builds {
        let resolved = resolve::resolve(ws, build, &options)?;
        let (mut products, targets): (Vec<String>, Vec<String>) =
            targets.into_iter().partition(|name| ws.products.contains_key(name));
        for name in &products {
            let product = &ws.products[name];
            product.check_names(name, ws)?;
            product.needs(ws).iter().try_for_each(|need| resolved.check_has(need))?;
        }
        targets.iter().chain(&products).try_for_each(|name| resolved.check_has(name))?;
        let mut targets = if all { everything(ws, &resolved) } else { targets };
        if all {
            products = resolved.products.keys().cloned().collect();
        }
        for need in products.iter().flat_map(|name| ws.products[name].needs(ws)) {
            if !targets.contains(&need) {
                targets.push(need);
            }
        }
        products.sort();
        products.dedup();
        requests.push(Request { resolved, targets, products });
    }
    Ok(requests)
}

fn options(args: &CommonArgs, keep_going: bool) -> Result<Options> {
    let limits = budget::limits()?;
    Ok(Options {
        jobs: args.jobs.unwrap_or(limits.cores).clamp(1, limits.cores),
        limits,
        keep_going,
        rehash: args.rehash,
        verbose: args.verbose,
        check_inputs: false,
        cache: cache_folder()?,
        cache_limit: cache_limit()?,
    })
}

fn run(args: &CommonArgs, ws: &manifest::Workspace, requests: Vec<Request>, options: &Options) -> Result<exec::Report> {
    let report = exec::build(ws, requests, options)?;
    for failure in &report.failures {
        eprintln!("{failure}\n");
    }
    write_report(args, &report)?;
    let seconds = report.ms as f64 / 1000.0;
    if report.failures.is_empty() {
        eprintln!("built {} units in {seconds:.2} s: {} actions run", report.units, report.ran.len());
    } else {
        eprintln!("failed after {seconds:.2} s: {}", counted(report.failures.len(), "error"));
    }
    Ok(report)
}

/// Such as `1 error` or `2 errors`.
fn counted(number: usize, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

fn write_report(args: &CommonArgs, report: &exec::Report) -> Result<()> {
    if let Some(path) = &args.report {
        let text = serde_json::to_vec_pretty(report).map_err(|e| Error(e.to_string()))?;
        std::fs::write(path, text).map_err(|e| Error(format!("cannot write {}: {e}", path.display())))?;
    }
    Ok(())
}

fn cache_folder() -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(folder) = var("ROBIN_CACHE") {
        return std::path::absolute(folder).map_err(|e| Error(format!("ROBIN_CACHE: {e}")));
    }
    let folder = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Caches"))
    } else {
        var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))
    };
    match folder {
        Some(folder) => Ok(folder.join("robin")),
        None => fail!("cannot tell where to keep the cache; set ROBIN_CACHE"),
    }
}
