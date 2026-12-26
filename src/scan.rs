//! What a source includes, provides and imports.
use crate::cache::{Cache, Kind};
use crate::compiler::Scanning;
use crate::files::{self, FastHasher, Files, Hash};
use crate::process::{Done, run};
use crate::resolve::Language;
use crate::toolchain::Toolchain;
use crate::{Error, Result, fail, layout};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Scan {
    /// Every file the compile reads as text, with its contents.
    pub deps: Vec<(String, Hash)>,
    /// The module it is the interface of; `a:b` for a partition.
    pub provides: Option<String>,
    pub requires: Vec<String>,
    /// What Robin has to say about it.
    pub said: String,
    /// If there was none, and the run goes on without it: whether the source may be the interface of some module.
    #[serde(skip)]
    pub failed: Option<bool>,
}

pub struct Scanner<'a> {
    pub toolchain: &'a Toolchain,
    pub files: &'a Files,
    pub cache: &'a Cache,
    pub root: &'a Path,
    /// A folder for files that last no longer than one scan.
    pub scratch: &'a Path,
    /// The folders the compiler searches for headers without being told to.
    pub system: &'a [String],
    /// What each header asks for, by its contents. Many sources read the same ones.
    pub asked: Mutex<HashMap<Hash, Arc<Asks>>>,
}

/// A scan, and which files could have been found instead of the ones it read.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    scan: Scan,
    asks: Asks,
    candidates: Hash,
}

/// What the files a scan read ask for beyond what they found.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Asks {
    /// The names in `__has_include`, and those of includes that go through `..`.
    names: BTreeSet<String>,
    /// Whether some `__has_include` is of a name only the preprocessor knows.
    any: bool,
    /// The names in `#embed`. Some compilers do not list these files.
    data: BTreeSet<String>,
    /// The files its inline assembly reads, and whether each is assembly too.
    embeds: BTreeSet<(String, bool)>,
    /// A directive in its inline assembly that does not say which file it reads.
    hidden: Option<String>,
}

/// How many versions of a source's headers to remember.
const KEPT: usize = 16;

impl Scanner<'_> {
    /// What a scan of `source` compiled with `args` is stored under.
    pub fn key(&self, args: &[String], source: &str) -> Result<Hash> {
        let (id, own) = (self.toolchain.id.to_string(), self.files.hash(source)?.to_string());
        let mut parts: Vec<&[u8]> = vec![b"scan 5", source.as_bytes(), id.as_bytes(), own.as_bytes()];
        parts.extend(args.iter().map(|a| a.as_bytes()));
        Ok(Hash::of(&parts))
    }

    /// The stored scan that still holds, if there is one.
    pub fn known(&self, key: Hash, args: &[String]) -> Option<Scan> {
        let records: Vec<Record> = self.cache.get(Kind::Scans, key)?;
        let folders = include_folders(args);
        let holds = |r: &Record| {
            r.scan.deps.iter().all(|(path, hash)| self.files.hash(path).is_ok_and(|now| now == *hash))
                && self.candidates(&r.scan, &r.asks, &folders).0 == r.candidates
        };
        records.into_iter().find(holds).map(|r| r.scan)
    }

    /// Scans `source` and stores the answer. Also returns the most memory it took. `key` has the contents of
    /// `flag_files`, which `args` have the compiler read.
    pub fn scan(&self, key: Hash, args: &[String], source: &str, flag_files: &[String]) -> Result<(Scan, u64)> {
        let folders = include_folders(args);
        let mut tries = 0;
        let mut before = None;
        let (scan, peak, asks, candidates) = loop {
            let start = SystemTime::now();
            let (mut scan, peak) = self.run(args, source)?;
            let mut asks = Asks::default();
            let mut data: BTreeSet<String> = BTreeSet::new();
            for (path, hash) in &scan.deps {
                let one = self.asks(path, *hash);
                asks.names.extend(one.names.iter().chain(&one.data).cloned());
                let folder = path.rsplit_once('/').map_or(".", |(folder, _)| folder);
                for name in &one.data {
                    data.extend(self.find(name, &folders));
                    data.extend(self.find(&format!("{folder}/{name}"), &[]));
                }
                // A system header's macros do not ask for the workspace's files, and nobody assembles its own from there.
                if is_project(path) || [layout::FETCH, layout::GEN].iter().any(|own| files::inside(path, own).is_some())
                {
                    asks.any |= one.any;
                    asks.embeds.extend(one.embeds.iter().cloned());
                    if let Some(directive) = &one.hidden {
                        scan.said += &unnamed(path, directive);
                    }
                }
            }
            let whole = self.embed(&mut scan, &asks.embeds, args)? && self.add_data(&mut scan, data)?;
            scan.said.truncate(scan.said.trim_end().len());
            asks.names.extend(asks.embeds.iter().map(|(name, _)| name.clone()));
            let (candidates, dirs) = self.candidates(&scan, &asks, &folders);
            // A header added while the compiler ran may be among the candidates and yet not have been found. The last
            // round's are from before this scan, so if they are the same, nothing that matters was added.
            if whole && (!self.files.forget_changed(&dirs, start) || before == Some(candidates)) {
                break (scan, peak, asks, candidates);
            }
            before = Some(candidates);
            tries += 1;
            if tries == 20 {
                fail!("the files {source} reads, or the folders they are in, keep changing; build again");
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        if let Some(path) = flag_files.iter().find(|path| !self.files.unchanged(path)) {
            fail!("{path} changed during the build; build again");
        }
        let mut records: Vec<Record> = self.cache.get(Kind::Scans, key).unwrap_or_default();
        records.insert(0, Record { scan: scan.clone(), asks, candidates });
        records.truncate(KEPT);
        self.cache.put(Kind::Scans, key, &records)?;
        Ok((scan, peak))
    }

    fn run(&self, args: &[String], source: &str) -> Result<(Scan, u64)> {
        if Language::of(source) == Some(Language::Asm) {
            // Only the assembler reads it.
            for _ in 0..20 {
                let mut deps = Vec::new();
                if self.add(&mut deps, source, SystemTime::now())? && self.assembled(&mut deps, args, None)? {
                    return Ok((Scan { deps, provides: None, requires: vec![], said: String::new(), failed: None }, 0));
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            fail!("the files {source} reads keep changing; build again");
        }
        let aside = self.scratch.join(self.cache.scratch_name());
        let scanning = self.toolchain.scan(args, source, &aside, self.root);
        // Again, if a file it read was being saved at the time.
        let mut tries = 0;
        loop {
            let start = SystemTime::now();
            let done = run(&scanning.cmd, self.scratch)?;
            match self.read(args, source, &scanning, &done, start)? {
                Some(scan) => return Ok((scan, done.peak_bytes)),
                None if tries == 5 => fail!("the files {source} includes keep changing; build again"),
                None => tries += 1,
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// The scan that `scanning` left once it was `done`, or None if a file changed while it ran.
    fn read(
        &self,
        args: &[String],
        source: &str,
        scanning: &Scanning,
        done: &Done,
        start: SystemTime,
    ) -> Result<Option<Scan>> {
        let listed = std::fs::read_to_string(&scanning.depfile);
        let answer = match &scanning.answer {
            Some(file) => std::fs::read(file),
            None => Ok(done.stdout.clone()),
        };
        for file in std::iter::once(&scanning.depfile).chain(&scanning.answer) {
            let _ = std::fs::remove_file(file);
        }
        if !done.ok {
            let said = String::from_utf8_lossy(&done.stderr);
            let hint = self.toolchain.compiler.scan_hint(&said).map(|hint| format!("\n{hint}")).unwrap_or_default();
            fail!("cannot scan {source}:\n{}{hint}", said.trim_end());
        }
        let listed = listed.map_err(|e| Error(format!("the scan of {source} listed no files: {e}")))?;
        let unreadable = |e: String| Error(format!("cannot read the scan of {source}: {e}"));
        let answer = answer.map_err(|e| unreadable(e.to_string()))?;
        let answer: P1689 = serde_json::from_slice(&answer).map_err(|e| unreadable(e.to_string()))?;
        let rule = answer.rules.into_iter().next().unwrap_or_default();

        let mut deps = Vec::new();
        for path in self.toolchain.read_list(&listed) {
            if !self.add(&mut deps, &path, start)? {
                return Ok(None);
            }
        }
        if Language::of(source) == Some(Language::PreprocessedAsm) && !self.assembled(&mut deps, args, None)? {
            return Ok(None);
        }
        deps.sort();
        deps.dedup();
        let mut requires: Vec<String> = rule.requires.into_iter().map(|m| m.logical_name).collect();
        requires.sort();
        requires.dedup();
        let checked = self.toolchain.compiler.check_requires(&requires);
        checked.map_err(|e| Error(format!("cannot scan {source}: {e}")))?;
        let provides = rule.provides.into_iter().next().map(|m| m.logical_name);
        Ok(Some(Scan { deps, provides, requires, said: String::new(), failed: None }))
    }

    /// Adds a file that was read since `start` to `deps`. False if it has changed since.
    fn add(&self, deps: &mut Vec<(String, Hash)>, path: &str, start: SystemTime) -> Result<bool> {
        let Some(hash) = self.files.hash_read(path, start)? else {
            if self.files.is_known(path) {
                fail!("{path} changed during the build; build again");
            }
            return Ok(false);
        };
        deps.push((path.into(), hash));
        Ok(true)
    }

    /// Adds the files that the assembler will read for those in `deps`, which no depfile lists. False if one changed.
    /// If a name cannot be told, `said` gets a warning; without it, that is an error.
    fn assembled(
        &self,
        deps: &mut Vec<(String, Hash)>,
        args: &[String],
        mut said: Option<&mut String>,
    ) -> Result<bool> {
        let folders = include_folders(args);
        // Files that are only copied are not among these, since what is in them is no assembly.
        let mut pending: Vec<String> = deps.iter().map(|(path, _)| path.clone()).collect();
        let mut seen: HashSet<String> = pending.iter().cloned().collect();
        while let Some(from) = pending.pop() {
            let start = SystemTime::now();
            let text = std::fs::read(self.root.join(&from)).map_err(|e| Error(format!("cannot read {from}: {e}")))?;
            let (named, hidden) = assembler_files(&String::from_utf8_lossy(&text));
            match (hidden, &mut said) {
                (Some(directive), Some(said)) => said.push_str(&unnamed(&from, &directive)),
                (Some(directive), None) => {
                    fail!("{from}: `{directive}`: name the file outright, so that Robin knows it")
                }
                (None, _) => {}
            }
            for (name, is_source) in named {
                for path in self.find(&name, &folders) {
                    if is_source && seen.insert(path.clone()) {
                        pending.push(path.clone());
                    }
                    if !deps.iter().any(|(known, _)| *known == path) && !self.add(deps, &path, start)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Adds to `scan` the files that inline assembly reads, and those they read. False if one changed.
    fn embed(&self, scan: &mut Scan, names: &BTreeSet<(String, bool)>, args: &[String]) -> Result<bool> {
        let folders = include_folders(args);
        let (mut found, mut copied) = (Vec::new(), Vec::new());
        for (name, is_source) in names {
            let to = if *is_source { &mut found } else { &mut copied };
            for path in self.find(name, &folders) {
                if !self.add(to, &path, SystemTime::now())? {
                    return Ok(false);
                }
            }
        }
        if !self.assembled(&mut found, args, Some(&mut scan.said))? {
            return Ok(false);
        }
        if !names.is_empty() {
            scan.deps.extend(copied);
            scan.deps.extend(found);
            scan.deps.sort();
            scan.deps.dedup();
        }
        Ok(true)
    }

    /// Adds to `scan` the files that `#embed` reads and the compiler did not list. False if one changed.
    fn add_data(&self, scan: &mut Scan, mut data: BTreeSet<String>) -> Result<bool> {
        for (path, _) in &scan.deps {
            data.remove(&files::normal(path));
        }
        for path in &data {
            if !self.add(&mut scan.deps, path, SystemTime::now())? {
                return Ok(false);
            }
        }
        scan.deps.sort();
        Ok(true)
    }

    /// The files that the assembler may mean by `name`: from the root, where the compiler runs, or in the include
    /// folders. Which of several it takes depends on the flags' kinds, so all of them count.
    fn find(&self, name: &str, folders: &[String]) -> Vec<String> {
        let places = std::iter::once(name.to_string()).chain(folders.iter().map(|f| format!("{f}/{name}")));
        places.map(|p| files::normal(&p)).filter(|p| self.files.is_file(p)).collect()
    }

    fn asks(&self, path: &str, hash: Hash) -> Arc<Asks> {
        if let Some(known) = self.asked.lock().unwrap().get(&hash) {
            return known.clone();
        }
        let text = std::fs::read(self.root.join(path)).unwrap_or_default();
        let asks = Arc::new(Asks::of(&String::from_utf8_lossy(&text)));
        self.asked.lock().unwrap().entry(hash).or_insert(asks).clone()
    }

    /// Stands for the files an include of `scan` could have found instead of the one it did, or that a file it read
    /// asks for: whatever is where a search would look, but was not read. If it changes, an include may now find
    /// another file. Also returns the folders it looked in first.
    fn candidates(&self, scan: &Scan, asks: &Asks, folders: &[String]) -> (Hash, Vec<String>) {
        let read: HashSet<Cow<str>, FastHasher> =
            scan.deps.iter().map(|(path, _)| files::normal_or_same(path)).collect();
        // A file read as `a/b/c.h` may have been asked for as `c.h`, `b/c.h` or `a/b/c.h`; here by what each starts with.
        let mut endings: HashMap<&str, Vec<&str>, FastHasher> = HashMap::default();
        let mut seen: HashSet<&str, FastHasher> = HashSet::default();
        for path in &read {
            let starts = std::iter::once(0).chain(path.match_indices('/').map(|(at, _)| at + 1));
            // The longest comes first. If another file has it too, that one has all the shorter ones as well.
            for ending in starts.map(|at| &path[at..]).filter(|e| !e.is_empty()).take_while(|e| seen.insert(e)) {
                endings.entry(ending.split('/').next().unwrap_or(ending)).or_default().push(ending);
            }
        }
        let own: HashSet<&str, FastHasher> =
            read.iter().map(|path| path.rsplit_once('/').map_or(".", |(dir, _)| dir)).collect();
        let own = own.into_iter().map(String::from);
        let mut dirs: BTreeSet<String> = folders.iter().map(|f| files::normal(f)).chain(own).collect();
        // The compiler's folders go by their number: a toolchain may be somewhere else in every checkout.
        let system = self.system.iter().filter(|d| !dirs.contains(*d)).cloned().collect::<Vec<_>>();

        let mut found: BTreeSet<String> = BTreeSet::new();
        let named = dirs.iter().map(|d| (d, None));
        let numbered = system.iter().enumerate().map(|(i, d)| (d, Some(i)));
        let mut path = String::new();
        for (dir, number) in named.chain(numbered) {
            let inside = self.files.folder(dir);
            // Beyond a link, a folder with `..` in its name is not the one that its normal name means.
            let is_plain = files::is_normal(dir);
            let mut check = |ending: &str| {
                path.clear();
                path.extend([dir, "/", ending]);
                let path = files::normal_or_same(&path);
                let is_file = || match is_plain && !ending.contains('/') {
                    true => inside.get(ending) == Some(&false),
                    false => self.files.is_file(&path),
                };
                if !read.contains(&path) && is_file() {
                    found.insert(match number {
                        Some(i) => format!("system {i}/{ending}"),
                        None => format!("{dir}/{ending}"),
                    });
                }
            };
            if inside.len() < endings.len() {
                inside.keys().filter_map(|name| endings.get(name.as_str())).flatten().for_each(|e| check(e));
            } else {
                let known = |first: &str| inside.contains_key(first);
                endings.iter().filter(|(first, _)| known(first)).flat_map(|(_, e)| e).for_each(|e| check(e));
            }
            asks.names.iter().for_each(|name| check(name));
        }
        if asks.any {
            let own: Vec<String> =
                dirs.iter().filter(|d| is_project(d) || files::inside(d, layout::FETCH).is_some()).cloned().collect();
            found.extend(self.files.under(&own));
        }
        dirs.extend(system);
        (Hash::of(&found.iter().map(|f| f.as_bytes()).collect::<Vec<_>>()), dirs.into_iter().collect())
    }
}

impl Asks {
    /// What a file with the contents `text` asks for.
    fn of(text: &str) -> Asks {
        let mut asks = Asks::default();
        const HAS: &str = "__has_include";
        for (at, _) in text.match_indices(HAS) {
            let rest = &text[at + HAS.len()..];
            let rest = rest.strip_prefix("_next").unwrap_or(rest).trim_start();
            let Some(name) = rest.strip_prefix('(').map(str::trim_start) else { continue };
            match quoted(name) {
                Some(name) => drop(asks.names.insert(name.into())),
                None => asks.any = true,
            }
        }
        if text.contains("../") {
            for line in text.lines().map(str::trim_start).filter(|l| l.starts_with('#')) {
                let names = line.match_indices(['"', '<']).filter_map(|(at, _)| quoted(&line[at..]));
                asks.names.extend(names.filter(|n| n.contains("../")).map(String::from));
            }
        }
        if text.contains("embed") {
            let directives = text.lines().filter_map(|l| l.trim_start().strip_prefix('#'));
            let names = directives.filter_map(|d| quoted(d.trim_start().strip_prefix("embed")?.trim_start()));
            asks.data.extend(names.map(String::from));
        }
        // Looking for these takes longer, and hardly any file has them.
        let has = |word: &str| text.as_bytes().windows(word.len()).any(|w| w.eq_ignore_ascii_case(word.as_bytes()));
        if text.contains("asm") && (has(".incbin") || has(".include")) {
            for (names, hidden) in strings(text).iter().map(|s| assembler_files(s)) {
                asks.embeds.extend(names);
                asks.hidden = hidden.or(asks.hidden);
            }
        }
        asks
    }
}

/// The contents of the string literals in C or C++, with those that follow each other joined.
fn strings(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    // The literal that the next one may continue.
    let mut open: Option<String> = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let raw = rest.strip_prefix("R\"").and_then(|r| r.split_once('(')).filter(|(mark, _)| mark.len() <= 16);
        if let Some((mark, inside)) = raw {
            let end = format!("){mark}\"");
            let (inside, after) = inside.split_once(end.as_str()).unwrap_or((inside, ""));
            open.get_or_insert_default().push_str(inside);
            rest = after;
        } else if c == '"' || (c == '\'' && !text[..text.len() - rest.len()].ends_with(|c: char| c.is_ascii_digit())) {
            // A quote after a digit separates it from others.
            let mut inside = String::new();
            let mut chars = rest[1..].char_indices();
            let mut end = rest.len();
            while let Some((at, next)) = chars.next() {
                match next {
                    '\\' => match chars.next() {
                        Some((_, 'n')) => inside.push('\n'),
                        Some((_, 't')) => inside.push('\t'),
                        Some((_, '\n')) | None => {}
                        // The end of a line on Windows.
                        Some((at, '\r')) if rest[1 + at..].starts_with("\r\n") => _ = chars.next(),
                        Some((_, other)) => inside.push(other),
                    },
                    _ if next == c || next == '\n' => {
                        end = at + 2;
                        break;
                    }
                    _ => inside.push(next),
                }
            }
            if c == '"' {
                open.get_or_insert_default().push_str(&inside);
            } else {
                found.extend(open.take());
            }
            rest = &rest[end..];
        } else if rest.starts_with("//") {
            rest = rest.find('\n').map_or("", |at| &rest[at..]);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else {
            if !c.is_whitespace() {
                found.extend(open.take());
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    found.extend(open);
    found
}

/// Whether a line of `text` imports `module`.
pub fn imports(text: &str, module: &str) -> bool {
    let is_it = |rest: &str| rest.trim_start().strip_prefix(module).is_some_and(|r| r.trim_start().starts_with(';'));
    text.lines().filter_map(after_import).any(is_it)
}

/// Whether a line of `text` imports anything. It may say so of one that a comment or an `#if` hides.
pub fn has_import(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let is_name = |c: char| c.is_alphabetic() || c == '_';
    // Comments may stand before and after the word, so each end of one may be where the line really starts.
    text.lines().flat_map(|line| line.split("*/")).filter_map(after_import).any(|rest| {
        let name = rest.trim_start();
        name.starts_with([':', '<', '"', '/', '\\']) || (name.len() < rest.len() && name.starts_with(is_name))
    })
}

/// What follows `import` in a line that starts with it.
fn after_import(line: &str) -> Option<&str> {
    let line = line.trim_start();
    line.strip_prefix("export").map_or(line, str::trim_start).strip_prefix("import")
}

/// The warning about a directive that names no file outright.
fn unnamed(path: &str, directive: &str) -> String {
    format!(
        "warning: {path}: `{directive}` does not name its file outright, so Robin will not notice when that changes\n"
    )
}

/// The files named by the `.include` and `.incbin` directives in `text`, and whether each is assembly too. Also
/// returns a directive whose file cannot be told, if there is one.
fn assembler_files(text: &str) -> (Vec<(String, bool)>, Option<String>) {
    let mut hidden = None;
    let mut found = Vec::new();
    for statement in text.lines().flat_map(|line| line.split(';')) {
        // Labels may come first.
        let mut statement = statement.trim_start();
        while let Some((_, rest)) = statement.split_once(':').filter(|(label, _)| !label.contains(['"', ' ', '\t'])) {
            statement = rest.trim_start();
        }
        // The assembler takes capitals as well.
        let directive = [".include", ".incbin"]
            .into_iter()
            .find(|d| statement.get(..d.len()).is_some_and(|start| start.eq_ignore_ascii_case(d)));
        let Some(directive) = directive else { continue };
        let name = &statement[directive.len()..];
        if !name.starts_with(['"', ' ', '\t']) {
            continue;
        }
        match quoted(name.trim_start()).filter(|n| !n.contains('\\')) {
            Some(name) => found.push((name.to_string(), directive == ".include")),
            None => hidden = Some(statement.trim_end().to_string()),
        }
    }
    (found, hidden)
}

/// The name in the `"…"` or `<…>` that `text` starts with.
fn quoted(text: &str) -> Option<&str> {
    let end = match text.chars().next()? {
        '"' => '"',
        '<' => '>',
        _ => return None,
    };
    let name = &text[1..];
    let name = &name[..name.find([end, '\n'])?];
    (!name.is_empty() && text[1 + name.len()..].starts_with(end)).then_some(name)
}

/// Whether a path is the workspace's own, not a toolchain's or a generated one, which never change in place.
fn is_project(path: &str) -> bool {
    !layout::is_own(path) && !Path::new(path).is_absolute()
}

/// The folders `args` search for headers and embedded files.
fn include_folders(args: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if let Some(folder) =
            ["--embed-dir=", "--embed-dir", "-isystem-after", "-isystem", "-iquote", "-idirafter", "-I"]
                .iter()
                .find_map(|f| arg.strip_prefix(f))
        {
            let folder = if folder.is_empty() { args.next().cloned() } else { Some(folder.to_string()) };
            found.extend(folder);
        }
    }
    found
}

/// The parts Robin needs of a scan's answer.
#[derive(Deserialize)]
struct P1689 {
    rules: Vec<Rule>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Rule {
    provides: Vec<Module>,
    requires: Vec<Module>,
}

#[derive(Deserialize)]
struct Module {
    #[serde(rename = "logical-name")]
    logical_name: String,
}

/// Whether a source belongs to a named module, as its interface, a partition or an implementation. Told from the
/// first words of the source, since it decides flags the scan itself needs. They cannot be inside an `#if`.
pub fn is_module_unit(text: &str) -> bool {
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    let word = |rest: &str| rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
    let mut depth = 0;
    rest = skip_blank(rest, &mut depth);
    if depth > 0 {
        return false;
    }
    if rest[..word(rest)] == *"export" {
        rest = skip_blank(&rest["export".len()..], &mut depth);
    }
    if rest[..word(rest)] != *"module" {
        return false;
    }
    rest = skip_blank(&rest["module".len()..], &mut depth);
    rest.starts_with(|c: char| c == ';' || c == '_' || c.is_alphabetic())
}

/// Skips spaces, comments and preprocessor lines. Counts in `depth` how many conditionals it is in then.
fn skip_blank<'a>(mut rest: &'a str, depth: &mut usize) -> &'a str {
    loop {
        rest = rest.trim_start();
        if rest.starts_with("//") || rest.starts_with('#') {
            let directive = rest.strip_prefix('#').map_or("", str::trim_start);
            if directive.starts_with("if") {
                *depth += 1;
            } else if directive.starts_with("endif") {
                *depth = depth.saturating_sub(1);
            }
            // To the end of the line, or of the lines a backslash joins to it.
            loop {
                let Some((line, more)) = rest.split_once('\n') else { return "" };
                rest = more;
                if !line.trim_end_matches('\r').ends_with('\\') {
                    break;
                }
            }
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, more)| more);
        } else {
            return rest;
        }
    }
}

/// The files a make-style depfile lists, with `/` separators. There may be several rules.
pub fn parse_depfile(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut path = String::new();
    // Whether the current rule's targets are behind us.
    let mut listing = false;
    let mut chars = text.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        let mut continued = false;
        match c {
            '\\' => match chars.peek() {
                Some(' ' | '#') => path.extend(chars.next()),
                Some('\n' | '\r') => {
                    chars.next_if_eq(&'\r');
                    chars.next_if_eq(&'\n');
                    continued = true;
                }
                _ => path.push('/'),
            },
            '$' if chars.peek() == Some(&'$') => path.extend(chars.next()),
            c if !c.is_whitespace() => path.push(c),
            _ => {}
        }
        if continued || c.is_whitespace() {
            let word = std::mem::take(&mut path);
            if listing && !word.is_empty() {
                found.push(word);
            } else if word.ends_with(':') {
                listing = true;
            }
        }
        if c == '\n' {
            listing = false;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{manifest, toolchain};
    use std::fs;
    use std::path::PathBuf;

    fn llvm() -> PathBuf {
        PathBuf::from(std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into()))
    }

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(files: &[(&str, &str)]) -> Fixture {
            let f = Fixture { dir: tempfile::tempdir().unwrap() };
            f.put("w/robin.toml", &format!("[toolchain.t]\nroot = {:?}\n", llvm()));
            fs::create_dir_all(f.root().join(layout::TMP)).unwrap();
            files.iter().for_each(|(p, t)| f.put(&format!("w/{p}"), t));
            f
        }
        fn root(&self) -> PathBuf {
            self.dir.path().join("w")
        }
        fn put(&self, path: &str, text: &str) {
            let path = self.dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        /// Scans as a new run of Robin would.
        fn scan(&self, source: &str, flags: &[&str]) -> Result<(Scan, bool)> {
            let ws = manifest::load(&self.root())?;
            let cache = Cache::open(&self.dir.path().join("cache"))?;
            let files = Files::open(&ws.root, false);
            let toolchain = toolchain::open(&ws, "t", &files, &cache)?;
            let mut args = toolchain.base_flags.clone();
            args.push("-std=c++23".into());
            args.extend(flags.iter().map(|f| f.to_string()));
            let scratch = ws.root.join(layout::TMP);
            let system = &toolchain.search_folders(&args, &ws.root)?;
            let scanner = Scanner {
                toolchain: &toolchain,
                files: &files,
                cache: &cache,
                root: &ws.root,
                scratch: &scratch,
                system,
                asked: Mutex::default(),
            };
            let key = scanner.key(&args, source)?;
            match scanner.known(key, &args) {
                Some(scan) => Ok((scan, false)),
                None => Ok((scanner.scan(key, &args, source, &[])?.0, true)),
            }
        }
    }

    /// What `candidates` finds, by asking for every ending of every file in every folder.
    fn candidates_one_by_one(scanner: &Scanner, scan: &Scan, asks: &Asks, folders: &[String]) -> (Hash, Vec<String>) {
        let read: BTreeSet<String> = scan.deps.iter().map(|(path, _)| files::normal(path)).collect();
        let mut names = asks.names.clone();
        for path in &read {
            names.insert(path.clone());
            names.extend(path.match_indices('/').map(|(at, _)| path[at + 1..].to_string()));
        }
        let own = read.iter().map(|path| path.rsplit_once('/').map_or(".", |(dir, _)| dir).to_string());
        let mut dirs: BTreeSet<String> = folders.iter().map(|f| files::normal(f)).chain(own).collect();
        let system: Vec<String> = scanner.system.iter().filter(|d| !dirs.contains(*d)).cloned().collect();
        let mut found = BTreeSet::new();
        let labels = dirs.iter().map(|d| (d, d.clone()));
        for (dir, label) in labels.chain(system.iter().enumerate().map(|(i, d)| (d, format!("system {i}")))) {
            for name in &names {
                let path = files::normal(&format!("{dir}/{name}"));
                // An include only gets beyond a folder that is there.
                let first = name.split('/').next().unwrap();
                let reachable = asks.names.contains(name) || scanner.files.folder(dir).contains_key(first);
                if reachable && !read.contains(&path) && scanner.files.is_file(&path) {
                    found.insert(format!("{label}/{name}"));
                }
            }
        }
        dirs.extend(system);
        (Hash::of(&found.iter().map(|f| f.as_bytes()).collect::<Vec<_>>()), dirs.into_iter().collect())
    }

    #[test]
    fn candidates_are_those_that_asking_one_by_one_finds() {
        let f = Fixture::new(&[]);
        let names = ["a.h", "b.h", "x/a.h", "x/y/b.h", "y/a.h", ".h/a.h", "x/.b.h", "include/x/a.h", "include/a.h"];
        for dir in ["w", "w/inc", "w/lib/include", "w/.robin/gen", "sys/c++/16", "sys/c++", "other/deep"] {
            // Not all of them everywhere.
            names.iter().filter(|n| (n.len() + dir.len()) % 3 != 0).for_each(|n| f.put(&format!("{dir}/{n}"), ""));
        }
        let outside = |p: &str| f.dir.path().join(p).to_str().unwrap().replace('\\', "/");
        #[allow(unused_mut)]
        let mut system = vec![outside("sys/c++/16"), outside("sys/c++/16/../../c++"), outside("sys//c++"), "/".into()];
        #[cfg(unix)]
        {
            // Here `..` leads elsewhere than its spelling says.
            std::os::unix::fs::symlink(f.dir.path().join("other/deep"), f.dir.path().join("sys/link")).unwrap();
            system.extend([outside("sys/link/.."), outside("sys/link/../deep"), outside("sys/link")]);
        }
        let ws = manifest::load(&f.root()).unwrap();
        let cache = Cache::open(&f.dir.path().join("cache")).unwrap();
        let files = Files::open(&ws.root, false);
        let toolchain = toolchain::open(&ws, "t", &files, &cache).unwrap();
        let scratch = ws.root.join(layout::TMP);
        let (root, asked) = (&ws.root, Mutex::default());
        let scanner = Scanner {
            toolchain: &toolchain,
            files: &files,
            cache: &cache,
            root,
            scratch: &scratch,
            system: &system,
            asked,
        };
        let mut all: Vec<String> = walk_all(f.dir.path()).iter().map(|p| outside(p)).collect();
        let inside: Vec<String> = all.iter().filter_map(|p| p.strip_prefix(&outside("w/"))).map(String::from).collect();
        all.extend(inside.iter().map(|p| format!("./{p}")).chain(inside.iter().map(|p| format!("inc/../{p}"))));
        all.extend(inside);
        let asked = ["b.h", "../a.h", "x/../a.h", "./b.h", "x", "", "x/", "x//a.h", "..", ".h/a.h", "gone/../a.h"];
        let folders = ["inc", "./lib/include/", "lib/../inc/x", "", ".", "none"].map(String::from);
        // The same choices in every run.
        let mut seed = 7u64;
        let mut chance = |one_in: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33).is_multiple_of(one_in)
        };
        let mut kinds = HashSet::new();
        for round in 0..400 {
            let few = [2, 9, 40][round % 3];
            let deps = all.iter().filter(|_| chance(few)).map(|p| (p.clone(), Hash::of(&[]))).collect();
            let scan = Scan { deps, ..Scan::default() };
            let asks =
                Asks { names: asked.iter().filter(|_| chance(4)).map(|n| n.to_string()).collect(), ..Asks::default() };
            let folders: Vec<String> = folders.iter().filter(|_| chance(2)).cloned().collect();
            let answer = scanner.candidates(&scan, &asks, &folders);
            assert_eq!(answer, candidates_one_by_one(&scanner, &scan, &asks, &folders), "{scan:?} {folders:?}");
            kinds.insert(answer.0.to_string());
        }
        assert!(kinds.len() > 300, "{}", kinds.len());
    }

    /// Every file under `dir`, those in hidden folders too.
    fn walk_all(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in fs::read_dir(next).unwrap().flatten() {
                match entry.file_type().unwrap().is_dir() {
                    true => pending.push(entry.path()),
                    false => found.push(entry.path().strip_prefix(dir).unwrap().to_str().unwrap().replace('\\', "/")),
                }
            }
        }
        found.sort();
        found
    }

    /// The workspace's files. On a Mac, clang reads one of the SDK's too.
    fn deps(scan: &Scan) -> Vec<&str> {
        scan.deps.iter().map(|(p, _)| p.as_str()).filter(|p| is_project(p)).collect()
    }

    #[test]
    fn module_unit_detection() {
        for yes in [
            "export module a;",
            "module a;",
            "module a.b:c;",
            "  // c\nmodule;\n#include <x>\nexport module a:b;",
            "/* one */ export /* two */ module a;",
            "\u{feff}module a;",
            "#undef X\nmodule a;",
        ] {
            assert!(is_module_unit(yes), "{yes:?}");
        }
        for no in [
            "",
            "import a;",
            "int module;",
            "/* module a; */ int x;",
            "// module a;\nint x;",
            "export int x;",
            "module::x y;",
            "modules a;",
            "#define A \\\nmodule a;\nint x;",
        ] {
            assert!(!is_module_unit(no), "{no:?}");
        }
    }

    #[test]
    fn import_detection() {
        for yes in [
            "import a;",
            "int x;\n\texport import a.b;",
            "import :part;",
            "import<h>;",
            "#if X\nimport _a;\n#endif",
            "\u{feff}import a;",
            "/* c */ import a;",
            "import/**/a;",
            "import /* c */ a;",
            "/* c\n d */ import a;",
            "/* c */ /* d */ export /* e */ import /* f */ a;",
            "import \\\n a;",
        ] {
            assert!(has_import(yes), "{yes:?}");
        }
        for no in [
            "",
            "// import a;",
            "int important;\nimportant = 1;",
            "import = 1;",
            "import(1);",
            "#import <a>",
            "/* c */ int a;",
        ] {
            assert!(!has_import(no), "{no:?}");
        }
    }

    #[test]
    fn depfile_paths_with_spaces_hashes_and_backslashes() {
        let text = "x: a.cpp \\\n  with\\ space.h \\\r\n  h\\#sh.h d$$r.h src\\win\\x.h C:/abs/y.h\n";
        assert_eq!(parse_depfile(text), ["a.cpp", "with space.h", "h#sh.h", "d$r.h", "src/win/x.h", "C:/abs/y.h"]);
        assert!(parse_depfile("x:\n").is_empty());
        let several = "C:/out/a.o b.o: a.cpp \\\n  a.h\r\n\na.h:\n\n# env-dep:X=1\nC:/out/c.o: c.cpp\n";
        assert_eq!(parse_depfile(several), ["a.cpp", "a.h", "c.cpp"]);
    }

    #[test]
    fn scan_reports_provides_and_requires() {
        let f = Fixture::new(&[
            ("p.cppm", "module;\n#include \"h.h\"\nexport module m:p;\nimport other;\nexport import :q;\n"),
            ("i.cpp", "module m;\nimport other;\n"),
            ("h.h", "#pragma once\n"),
            ("src dir/é#.cpp", "#include \"h.h\"\nimport other;\n"),
            ("src dir/h.h", ""),
        ]);
        let (scan, ran) = f.scan("p.cppm", &[]).unwrap();
        assert!(ran);
        assert_eq!(scan.provides.as_deref(), Some("m:p"));
        assert_eq!(scan.requires, ["m:q", "other"]);
        assert_eq!(deps(&scan), ["h.h", "p.cppm"]);
        let (scan, _) = f.scan("i.cpp", &[]).unwrap();
        assert_eq!((scan.provides, scan.requires), (None, vec!["m".to_string(), "other".into()]));
        assert_eq!(deps(&f.scan("src dir/é#.cpp", &[]).unwrap().0), ["src dir/h.h", "src dir/é#.cpp"]);
    }

    #[test]
    fn second_scan_is_cached() {
        let f = Fixture::new(&[("a.cpp", "#include \"h.h\"\n"), ("h.h", "")]);
        let first = f.scan("a.cpp", &[]).unwrap();
        assert_eq!(f.scan("a.cpp", &[]).unwrap(), (first.0.clone(), false));
        assert!(f.scan("a.cpp", &["-DX"]).unwrap().1, "other flags");
        f.put("w/h.h", "import m;\n");
        let changed = f.scan("a.cpp", &[]).unwrap();
        assert!(changed.1 && changed.0.requires == ["m"]);
        f.put("w/h.h", "");
        assert_eq!(f.scan("a.cpp", &[]).unwrap(), (first.0, false), "both versions are kept");
    }

    #[test]
    fn new_header_earlier_on_the_path_rescans() {
        let f = Fixture::new(&[("a.cpp", "#include <sub/h.h>\n"), ("two/sub/h.h", ""), ("one/x", "")]);
        let flags = ["-Ione", "-Itwo"];
        assert_eq!(deps(&f.scan("a.cpp", &flags).unwrap().0), ["a.cpp", "two/sub/h.h"]);
        f.put("w/one/sub/h.h", "");
        let (scan, ran) = f.scan("a.cpp", &flags).unwrap();
        assert!(ran);
        assert_eq!(deps(&scan), ["a.cpp", "one/sub/h.h"]);
    }

    #[test]
    fn new_file_beside_an_includer_rescans() {
        let f = Fixture::new(&[("src/a.cpp", "#include \"h.h\"\n"), ("inc/h.h", "")]);
        assert_eq!(deps(&f.scan("src/a.cpp", &["-Iinc"]).unwrap().0), ["inc/h.h", "src/a.cpp"]);
        f.put("w/src/h.h", "");
        assert_eq!(deps(&f.scan("src/a.cpp", &["-Iinc"]).unwrap().0), ["src/a.cpp", "src/h.h"]);
    }

    #[test]
    fn new_file_named_in_has_include_rescans() {
        let text = "#if __has_include(<extra.h>)\nimport extra;\n#endif\n";
        let f = Fixture::new(&[("a.cpp", text), ("inc/x", "")]);
        assert!(f.scan("a.cpp", &["-Iinc"]).unwrap().0.requires.is_empty());
        assert!(!f.scan("a.cpp", &["-Iinc"]).unwrap().1);
        f.put("w/inc/extra.h", "");
        assert_eq!(f.scan("a.cpp", &["-Iinc"]).unwrap().0.requires, ["extra"]);
    }

    #[test]
    fn unrelated_new_file_does_not_rescan() {
        let f = Fixture::new(&[("a.cpp", "#include <h.h>\n"), ("inc/h.h", ""), ("elsewhere/x", "")]);
        f.scan("a.cpp", &["-Iinc"]).unwrap();
        f.put("w/inc/new.h", "");
        f.put("w/elsewhere/h.h", "");
        assert!(!f.scan("a.cpp", &["-Iinc"]).unwrap().1);
    }

    #[test]
    fn new_file_reached_through_dots_rescans() {
        let f = Fixture::new(&[("src/a.cpp", "#include \"../x/h.h\"\n"), ("inc/deep/y", ""), ("x/h.h", "")]);
        fs::remove_file(f.root().join("x/h.h")).unwrap();
        f.put("w/inc/x/h.h", "");
        assert!(f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
        assert!(!f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
        f.put("w/x/h.h", "");
        assert!(f.scan("src/a.cpp", &["-Iinc/deep"]).unwrap().1);
    }

    /// Adds `new`, which hides the header `a.cpp` read, and expects a scan that finds it.
    fn hides(f: &Fixture, flags: &[&str], new: &str) {
        assert!(f.scan("a.cpp", flags).unwrap().0.requires.is_empty());
        assert!(!f.scan("a.cpp", flags).unwrap().1);
        f.put(new, "import hidden;\n");
        assert_eq!(f.scan("a.cpp", flags).unwrap().0.requires, ["hidden"], "{new}");
    }

    #[test]
    fn hiding_header_is_seen_in_folders_of_any_name() {
        for folder in ["target", ".hidden", "deep/target/x"] {
            let (source, two) = (format!("#include <{folder}/h.h>\n"), format!("two/{folder}/h.h"));
            let f = Fixture::new(&[("a.cpp", &source), (&two, "")]);
            hides(&f, &["-Ione", "-Itwo"], &format!("w/one/{folder}/h.h"));
        }
    }

    #[test]
    fn hiding_header_is_seen_outside_the_workspace() {
        let f = Fixture::new(&[("a.cpp", "#include <h.h>\n")]);
        f.put("two/h.h", "");
        let [one, two] = ["one", "two"].map(|d| f.dir.path().join(d).display().to_string());
        hides(&f, &["-isystem", &one, "-isystem", &two], "one/h.h");
    }

    #[cfg(unix)]
    #[test]
    fn hiding_header_is_seen_through_a_link() {
        let f = Fixture::new(&[("a.cpp", "#include <h.h>\n"), ("real2/h.h", ""), ("real1/x", "")]);
        for n in ["1", "2"] {
            std::os::unix::fs::symlink(format!("real{n}"), f.root().join(format!("link{n}"))).unwrap();
        }
        hides(&f, &["-Ilink1", "-Ilink2"], "w/real1/h.h");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hiding_header_is_seen_in_clangs_own_folders() {
        let f = Fixture::new(&[("a.cpp", "#include <h.h>\n")]);
        f.put("sys/usr/include/h.h", "");
        let sysroot = format!("--sysroot={}", f.dir.path().join("sys").display());
        hides(&f, &["--target=x86_64-linux-gnu", &sysroot], "sys/usr/local/include/h.h");
    }

    #[test]
    fn has_include_in_a_library_outside_the_workspace_rescans() {
        let f = Fixture::new(&[("a.cpp", "#include <lib.h>\n"), ("inc/x", "")]);
        f.put("lib/lib.h", "#if __has_include(\"profile.h\")\n#include \"profile.h\"\n#endif\n");
        let lib = f.dir.path().join("lib").display().to_string();
        hides(&f, &["-Iinc", "-isystem", &lib], "w/inc/profile.h");
    }

    #[test]
    fn scan_errors_show_what_clang_said() {
        let f = Fixture::new(&[("a.cpp", "#include \"gone.h\"\n")]);
        let e = f.scan("a.cpp", &[]).unwrap_err().to_string();
        assert!(e.contains("a.cpp") && e.contains("gone.h"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn old_clang_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new(&[("a.cpp", "")]);
        for tool in ["clang++", "clang-scan-deps", "llvm-ar"] {
            f.put(&format!("old/bin/{tool}"), "#!/bin/sh\necho 'clang version 22.0.0 (x)'\n");
            let path = f.dir.path().join("old/bin").join(tool);
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        f.put("w/robin.toml", "[toolchain.t]\nroot = \"../old\"\n");
        let e = f.scan("a.cpp", &[]).unwrap_err().to_string();
        assert!(e.contains("clang version 22.0.0") && e.contains("23.1") && e.contains("toolchain `t`"), "{e}");
    }

    #[test]
    fn a_module_unit_starts_outside_of_conditionals() {
        for text in [
            "export module a;",
            "// x\nmodule;\n#if A\nint x;\n#endif\nexport module a;",
            "#if A\n#define B\n#endif\nmodule a;",
        ] {
            assert!(is_module_unit(text), "{text}");
        }
        // Clang refuses these, whether the condition holds or not.
        for text in ["#if 0\nexport module a;\n#endif\nint x;", "#if A\nint x;\n#else\nmodule b;\n#endif", "int x;"] {
            assert!(!is_module_unit(text), "{text}");
        }
    }
}
