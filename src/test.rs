//! Runs tests and reports on them. Their results are never kept: every request runs them again.
use crate::budget::Budget;
use crate::cache::{Cache, Kind};
use crate::exec::Options;
use crate::files::{Hash, replace};
use crate::manifest::{Test, glob};
use crate::process::{Cmd, Long, watch};
use crate::progress::{self, say};
use crate::schedule::{SMALL, Turn, schedule};
use crate::{Error, Result, fail, layout, tidy};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

type Tests = BTreeMap<String, Test>;
type Matcher = Box<dyn Fn(&str, &Test) -> bool>;

/// Keeps the tests asked for. A filter or label that fits none is a mistake.
pub fn choose(tests: &mut Tests, filters: &[String], labels: &[String], excluded: &[String]) -> Result<()> {
    if tests.is_empty() {
        fail!("no robin.toml declares a test");
    }
    let mut matchers: Vec<Matcher> = Vec::new();
    for filter in filters {
        let matcher: Matcher = if filter.contains('*') {
            let glob = glob(filter)?;
            Box::new(move |name, _| glob.is_match(name))
        } else {
            let filter = filter.clone();
            Box::new(move |name, test| name.contains(&filter) || test.run == filter)
        };
        if !tests.iter().any(|(name, test)| matcher(name, test)) {
            fail!("there is no test like `{filter}`{}", suggestion(tests, filter));
        }
        matchers.push(matcher);
    }
    for label in labels.iter().chain(excluded) {
        if !tests.values().any(|t| t.labels.contains(label)) {
            fail!("no test has the label `{label}`");
        }
    }
    let has = |test: &Test, labels: &[String]| labels.iter().any(|l| test.labels.contains(l));
    tests.retain(|name, test| {
        (matchers.is_empty() || matchers.iter().any(|m| m(name, test)))
            && (labels.is_empty() || has(test, labels))
            && !has(test, excluded)
    });
    if tests.is_empty() {
        fail!("no test fits all of these filters and labels");
    }
    Ok(())
}

/// The tests and programs whose names contain `filter` or are close to it, as a question, if there are any.
fn suggestion(tests: &Tests, filter: &str) -> String {
    let names: BTreeSet<&str> = tests.iter().flat_map(|(name, test)| [name.as_str(), &test.run]).collect();
    // Such a name is a program's, which only its whole name takes.
    let score = |name: &str| if name.contains(filter) { 1.0 } else { strsim::jaro_winkler(name, filter) };
    let scored = names.into_iter().map(|name| (score(name), name));
    let mut close: Vec<(f64, &str)> = scored.filter(|(score, _)| *score >= 0.85).collect();
    // Equal ones stay in the order of their names.
    close.sort_by(|a, b| b.0.total_cmp(&a.0));
    let close: Vec<String> = close.iter().take(3).map(|(_, name)| format!("`{name}`")).collect();
    match close.split_last() {
        None => String::new(),
        Some((last, [])) => format!(" (did you mean {last}?)"),
        Some((last, others)) => format!(" (did you mean {} or {last}?)", others.join(", ")),
    }
}

struct Ran {
    problem: Option<String>,
    said: String,
    seconds: f64,
}

/// The tests to run in a build.
pub struct Plan<'a> {
    pub build: &'a str,
    pub tests: &'a Tests,
    /// The path of each program that they run, and the arguments that go before a test's own.
    pub programs: &'a BTreeMap<String, (PathBuf, Vec<String>)>,
    /// Why some of them cannot run, which is a failure.
    pub unbuilt: &'a BTreeMap<String, String>,
}

/// Runs the tests. True if all of them passed.
pub fn run(root: &Path, plan: &Plan, options: &Options, junit: Option<&Path>) -> Result<bool> {
    let Plan { build, tests, programs, unbuilt } = plan;
    let begun = Instant::now();
    let cache = Cache::open(&options.cache)?;
    let budget = Budget::new(&cache, options.limits);
    let scratch = root.join(format!("{}/{}", layout::TMP, cache.scratch_name()));
    std::fs::create_dir_all(&scratch).map_err(|e| Error(format!("cannot create {}: {e}", scratch.display())))?;
    let folder = root.join(layout::OUT).join(build);
    let all: Vec<(&String, &Test)> = tests.iter().collect();
    let outputs = tests.iter().filter_map(|(name, test)| Some((test.output.clone()?, tidy::of_test(name))));
    tidy::placed(root, &cache, build, outputs.collect());
    let results: Vec<Mutex<Option<Ran>>> = all.iter().map(|_| Mutex::new(None)).collect();
    let errors = schedule(&vec![vec![]; all.len()], options.jobs, true, |i| {
        let (name, test) = all[i];
        if let Some(problem) = unbuilt.get(name) {
            say(&format!("test {name} failed: {problem}\n"));
            *results[i].lock().unwrap() =
                Some(Ran { problem: Some(problem.clone()), said: String::new(), seconds: 0.0 });
            return Ok(Turn::Done(()));
        }
        let stat = Hash::of(&[b"test", name.as_bytes()]);
        let last = cache.get::<u64>(Kind::Stats, stat);
        let Some(_slot) = budget.try_take(last.map_or(SMALL, |peak| peak + peak / 10))? else {
            return Ok(Turn::Full);
        };
        let log = scratch.join(i.to_string());
        let failed = |e| Error(format!("cannot keep what test {name} says: {e}"));
        let stderr = File::create(&log).map_err(failed)?;
        // What it prints goes to its file only once it has passed; until then, there is none.
        let output = test.output.as_ref().map(|path| (scratch.join(format!("{i}.out")), folder.join(path)));
        let stdout = match &output {
            None => stderr.try_clone(),
            Some((aside, file)) => match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => File::create(aside),
            },
        };
        let stdout = stdout.map_err(failed)?;
        let (program, mut args) = programs[&test.run].clone();
        args.extend_from_slice(&test.args);
        let env = test.env.clone();
        let cmd = Cmd { program, args, cwd: root.into(), env, long: Long::Direct };
        if options.verbose {
            say(&format!("{} {}", cmd.program.display(), cmd.args.join(" ")));
        }
        let _doing = progress::doing(format!("test {name}"));
        let start = Instant::now();
        let (problem, peak) = match watch(&cmd, stdout, stderr, Duration::from_secs(test.timeout)) {
            Ok(ended) => (ended.problem, Some(ended.peak_bytes)),
            Err(e) => (Some(e.0), None),
        };
        let seconds = start.elapsed().as_secs_f64();
        if let Some(peak) = peak.filter(|peak| last != Some(*peak)) {
            let _ = cache.put(Kind::Stats, stat, &peak);
        }
        let mut said = tail(&log).map_err(failed)?;
        let _ = std::fs::remove_file(&log);
        if let Some((aside, file)) = output {
            said = [tail(&aside).map_err(failed)?, said].join("\n").trim().to_string();
            let done = if problem.is_none() {
                std::fs::create_dir_all(file.parent().unwrap_or(&folder)).and_then(|()| replace(&aside, &file))
            } else {
                std::fs::remove_file(&aside)
            };
            done.map_err(failed)?;
        }
        match &problem {
            Some(problem) => say(&format!("test {name} failed ({problem}):\n{said}\n")),
            None if options.verbose => say(&format!("test {name} passed in {seconds:.2} s:\n{said}\n")),
            None => {}
        }
        *results[i].lock().unwrap() = Some(Ran { problem, said, seconds });
        Ok(Turn::Done(()))
    });
    progress::begin(0);
    let _ = std::fs::remove_dir_all(&scratch);
    if let Some(e) = errors.into_iter().next() {
        return Err(e);
    }
    let results: Vec<(&String, Ran)> = all
        .iter()
        .zip(results)
        .map(|((name, _), ran)| (*name, ran.into_inner().unwrap().expect("each test has run")))
        .collect();
    if let Some(path) = junit {
        let text = report(build, &results, begun.elapsed().as_secs_f64());
        std::fs::write(path, text).map_err(|e| Error(format!("cannot write {}: {e}", path.display())))?;
    }
    let failed: Vec<&str> = results.iter().filter(|(_, r)| r.problem.is_some()).map(|(n, _)| n.as_str()).collect();
    let (count, seconds) = (results.len(), begun.elapsed().as_secs_f64());
    let tests = if count == 1 { "test" } else { "tests" };
    if failed.is_empty() {
        eprintln!("{count} {tests} passed in {seconds:.2} s");
    } else {
        eprintln!("{} of {count} {tests} failed: {}", failed.len(), failed.join(", "));
    }
    Ok(failed.is_empty())
}

/// The end of a file, which is where a test says what went wrong.
fn tail(path: &Path) -> std::io::Result<String> {
    const MOST: u64 = 100_000;
    let mut file = File::open(path)?;
    let skipped = file.metadata()?.len().saturating_sub(MOST);
    file.seek(SeekFrom::Start(skipped))?;
    let mut bytes = Vec::new();
    file.take(MOST).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let note = if skipped > 0 { format!("({skipped} earlier bytes left out)\n") } else { String::new() };
    Ok(format!("{note}{}", text.trim_end()))
}

/// The results as JUnit's XML, which CI services read.
fn report(build: &str, results: &[(&String, Ran)], seconds: f64) -> String {
    let failures = results.iter().filter(|(_, r)| r.problem.is_some()).count();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n");
    let (build, count) = (escape(build), results.len());
    let _ = writeln!(
        out,
        "<testsuite name=\"{build}\" tests=\"{count}\" failures=\"{failures}\" errors=\"0\" time=\"{seconds:.3}\">"
    );
    for (name, ran) in results {
        let _ = write!(out, "<testcase name=\"{}\" classname=\"{build}\" time=\"{:.3}\"", escape(name), ran.seconds);
        let _ = match &ran.problem {
            None => writeln!(out, "/>"),
            Some(problem) => {
                writeln!(out, "><failure message=\"{}\">{}</failure></testcase>", escape(problem), escape(&ran.said))
            }
        };
    }
    out.push_str("</testsuite>\n</testsuites>\n");
    out
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' | '\t' => out.push(c),
            // XML has no way to write these.
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}
