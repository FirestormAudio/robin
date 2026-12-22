//! The command line.
use crate::exec::{self, Options, Request};
use crate::{Error, Result, budget, fail, manifest, resolve};
use clap::{Parser, Subcommand};
use std::collections::BTreeMap;
use std::path::PathBuf;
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
}

#[derive(clap::Args)]
struct BuildArgs {
    /// What to build: a build's name, or `build:target` for one of its targets
    #[arg(required = true, value_name = "BUILD[:TARGET]")]
    requests: Vec<String>,
    /// The workspace folder
    #[arg(short = 'C', value_name = "DIR", default_value = ".")]
    directory: PathBuf,
    /// How many actions to run at once
    #[arg(short, value_name = "N")]
    jobs: Option<usize>,
    /// After a failure, finish the work that does not depend on it
    #[arg(short, long)]
    keep_going: bool,
    /// Read every file again rather than trust timestamps
    #[arg(long)]
    rehash: bool,
    /// Set an option for this run only
    #[arg(long = "option", value_name = "NAME=VALUE")]
    options: Vec<String>,
    /// Write what was done to a JSON file
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,
    /// Print each command that runs
    #[arg(short, long)]
    verbose: bool,
}

/// 0 is success, 1 a failed build, and 2 a mistake in the request or the manifests.
pub fn main() -> ExitCode {
    let Command::Build(args) = Cli::parse().command;
    let ready = match prepare(&args) {
        Ok(ready) => ready,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    // What it leaves behind is a dead run's, which the next one clears.
    let stop = ctrlc::set_handler(|| {
        crate::process::kill_all();
        eprintln!("stopped");
        std::process::exit(130);
    });
    if let Err(e) = stop {
        eprintln!("warning: cannot handle Ctrl-C: {e}");
    }
    match build(&args, ready) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

type Ready = (manifest::Workspace, Vec<Request>, budget::Limits);

fn prepare(args: &BuildArgs) -> Result<Ready> {
    let ws = manifest::load(&args.directory)?;
    let mut options = BTreeMap::new();
    for option in &args.options {
        let Some((name, value)) = option.split_once('=') else {
            fail!("--option takes name=value, not `{option}`");
        };
        options.insert(name.to_string(), value.to_string());
    }
    // Several targets of one build are one request; a build without a target means all of it.
    let mut builds: Vec<(&str, Vec<String>, bool)> = Vec::new();
    for request in &args.requests {
        let (build, target) = match request.split_once(':') {
            Some((build, target)) => (build, Some(target)),
            None => (request.as_str(), None),
        };
        if let Some(target) = target
            && !ws.libraries.contains_key(target)
        {
            fail!("there is no target `{target}`");
        }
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
        let targets = if all { vec![] } else { targets };
        requests.push(Request { resolved: resolve::resolve(&ws, build, &options)?, targets });
    }
    Ok((ws, requests, budget::limits()?))
}

fn build(args: &BuildArgs, (ws, requests, limits): Ready) -> Result<bool> {
    let options = Options {
        jobs: args.jobs.unwrap_or(limits.cores).clamp(1, limits.cores),
        limits,
        keep_going: args.keep_going,
        rehash: args.rehash,
        verbose: args.verbose,
        cache: cache_folder()?,
    };
    let report = exec::build(&ws, requests, &options)?;
    for failure in &report.failures {
        eprintln!("{failure}\n");
    }
    if let Some(path) = &args.report {
        let text = serde_json::to_vec_pretty(&report).map_err(|e| Error(e.to_string()))?;
        std::fs::write(path, text).map_err(|e| Error(format!("cannot write {}: {e}", path.display())))?;
    }
    let seconds = report.ms as f64 / 1000.0;
    if report.failures.is_empty() {
        eprintln!("built {} units in {seconds:.2} s: {} actions run", report.units, report.ran.len());
    } else {
        eprintln!("failed after {seconds:.2} s: {} errors", report.failures.len());
    }
    Ok(report.failures.is_empty())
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
