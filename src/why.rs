//! Remembers what each action was last made from, to say why it had to be done again.
use crate::cache::{Cache, Kind};
use crate::files::{self, Hash};
use crate::{Result, layout};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;

/// Which action of a build.
#[derive(Clone)]
pub struct Id {
    pub build: String,
    pub kind: &'static str,
    /// The source or target, as messages name it.
    pub subject: String,
    /// The target that it is for.
    pub target: String,
    /// What else tells it from others, if that does not.
    pub more: String,
}

/// What an action is made from.
#[derive(Default, Serialize, Deserialize)]
pub struct Parts {
    flags: Vec<String>,
    /// What stands for the flags as they are, with the names of generated folders.
    exact: String,
    /// By name: what stands for its contents, and what to say if that is another.
    named: BTreeMap<String, (String, String)>,
    /// Files that it turned out to read.
    read: Vec<(String, Hash)>,
    /// Files that it looked for and did not find.
    absent: Vec<String>,
}

/// An action that was done, and why.
#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub kind: String,
    pub subject: String,
    pub target: String,
    pub why: String,
}

/// What is known of one build.
#[derive(Default, Serialize, Deserialize)]
struct Record {
    /// The key of each action when it was last done or found in the cache.
    last: BTreeMap<String, Hash>,
    /// What the last run did that did anything.
    done: Vec<Entry>,
}

#[derive(Default)]
struct Open {
    before: Record,
    last: HashMap<String, Hash>,
    done: Vec<Entry>,
}

/// How many flags or parts to name.
const MOST: usize = 5;

impl Parts {
    pub fn new(flags: &[String]) -> Parts {
        let exact = Hash::of(&flags.iter().map(|flag| flag.as_bytes()).collect::<Vec<_>>()).to_string();
        Parts { flags: flags.iter().map(|flag| settled(flag)).collect(), exact, ..Parts::default() }
    }

    pub fn add(&mut self, name: impl Into<String>, value: impl ToString) {
        self.put(name.into(), value.to_string(), "changed");
    }

    /// The object of a source.
    pub fn object(&mut self, source: &str, value: impl ToString) {
        self.put(layout::own_name(source).into(), value.to_string(), "gave another object");
    }

    pub fn file(&mut self, path: &str, hash: Hash) {
        let is_outside = Path::new(path).is_absolute() || files::inside(path, layout::TOOLCHAINS).is_some();
        let name = if is_outside { "a file outside the workspace" } else { layout::own_name(path) };
        self.put(name.into(), hash.to_string(), "changed");
    }

    pub fn found(&mut self, read: &[(String, Hash)], absent: &[String]) {
        self.read = read.to_vec();
        self.absent = absent.to_vec();
    }

    fn put(&mut self, name: String, value: String, verb: &str) {
        // Several files may have one name here. A change to any of them counts.
        let known = self.named.entry(name).or_insert((String::new(), verb.into()));
        known.0 =
            if known.0.is_empty() { value } else { Hash::of(&[known.0.as_bytes(), value.as_bytes()]).to_string() };
    }

    /// How these differ from what there was `before`.
    fn since(&self, before: &Parts, hash: impl Fn(&str) -> Option<Hash>) -> String {
        let mut all = Vec::new();
        let flags = |from: &[String], without: &[String]| {
            let new: Vec<&str> = from.iter().filter(|f| !without.contains(f)).map(|f| f.as_str()).collect();
            list(&new, " ")
        };
        if self.flags != before.flags {
            let added = Some(flags(&self.flags, &before.flags)).filter(|f| !f.is_empty());
            let gone = Some(flags(&before.flags, &self.flags)).filter(|f| !f.is_empty());
            let parts = [added.map(|f| format!("now also {f}")), gone.map(|f| format!("no longer {f}"))];
            let parts: Vec<String> = parts.into_iter().flatten().collect();
            all.push(match parts.is_empty() {
                true => "its flags are in another order, or as often as before".into(),
                false => format!("its flags changed: {}", parts.join(", ")),
            });
        }
        for (name, (value, verb)) in &self.named {
            match before.named.get(name) {
                None => all.push(format!("{name} is new")),
                Some((old, _)) if old != value => all.push(format!("{name} {verb}")),
                Some(_) => {}
            }
        }
        let gone = before.named.keys().filter(|name| !self.named.contains_key(*name));
        all.extend(gone.map(|name| format!("{name} is no longer part of it")));
        for (path, old) in &before.read {
            match hash(path) {
                None => all.push(format!("{} is gone", layout::own_name(path))),
                Some(now) if now != *old => all.push(format!("{} changed", layout::own_name(path))),
                Some(_) => {}
            }
        }
        all.extend(before.absent.iter().filter(|path| hash(path).is_some()).map(|path| format!("{path} is new")));
        match all.is_empty() {
            // Another file in the folder did.
            true if self.exact != before.exact => "a generated folder that its flags name changed".into(),
            true => "the cache no longer had its result".into(),
            false => list(&all.iter().map(|text| text.as_str()).collect::<Vec<_>>(), ", "),
        }
    }
}

fn list(all: &[&str], between: &str) -> String {
    match all.len() {
        count if count > MOST => format!("{} and {} more", all[..MOST].join(between), count - MOST),
        _ => all.join(between),
    }
}

/// `flag` without the part of a generated file's path that changes with its contents.
fn settled(flag: &str) -> String {
    let start = format!("{}/", layout::GEN);
    let mut parts = flag.split(&start);
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str(layout::GEN);
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_hexdigit()));
    }
    out
}

/// What a run learns, for every build it has to do with.
pub struct Journal<'a> {
    root: &'a Path,
    cache: &'a Cache,
    builds: Mutex<BTreeMap<String, Open>>,
}

impl<'a> Journal<'a> {
    pub fn new(root: &'a Path, cache: &'a Cache) -> Journal<'a> {
        Journal { root, cache, builds: Mutex::default() }
    }

    fn with<T>(&self, build: &str, act: impl FnOnce(&mut Open) -> T) -> T {
        let mut builds = self.builds.lock().unwrap();
        let open = builds
            .entry(build.into())
            .or_insert_with(|| Open { before: read(self.root, build).unwrap_or_default(), ..Open::default() });
        act(open)
    }

    /// Notes that `id` is about to be made from `parts`. `hash` gives the contents of a file, if it is there.
    pub fn begin(&self, id: &Id, parts: &Parts, hash: impl Fn(&str) -> Option<Hash>) {
        let last = self.with(&id.build, |open| open.before.last.get(&id.name()).copied());
        let why = match last.map(|key| self.cache.get::<Parts>(Kind::Stats, stored(key))) {
            None => "it was not built here before".into(),
            Some(None) => "what it was last made from is not known any more".into(),
            Some(Some(before)) => parts.since(&before, hash),
        };
        self.done(id, why);
    }

    pub fn done(&self, id: &Id, why: String) {
        let Id { subject, target, .. } = id.clone();
        self.with(&id.build, |open| {
            // It may be done twice, if the cache turns out to be damaged. The first time says more.
            if !open.done.iter().any(|e| e.kind == id.kind && e.subject == subject && e.target == target) {
                open.done.push(Entry { kind: id.kind.into(), subject, target, why });
            }
        });
    }

    /// Notes what the result of `key` was made from.
    pub fn made(&self, key: Hash, parts: &Parts) {
        // It is only there to explain things.
        let _ = self.cache.put(Kind::Stats, stored(key), parts);
    }

    /// Notes that `id` is now the result of `key`, wherever that came from.
    pub fn is(&self, id: &Id, key: Hash) {
        self.with(&id.build, |open| open.last.insert(id.name(), key));
    }

    pub fn save(self, aside: &Path) -> Result<()> {
        for (build, open) in self.builds.into_inner().unwrap() {
            let Open { mut before, last, done } = open;
            let is_new = |(name, key): (&String, &Hash)| before.last.get(name) != Some(key);
            if done.is_empty() && !last.iter().any(is_new) {
                continue;
            }
            before.last.extend(last);
            if !done.is_empty() {
                before.done = done;
            }
            let text = serde_json::to_vec(&before).map_err(|e| crate::Error(e.to_string()))?;
            files::write_whole(&self.root.join(layout::WHY).join(&build), &text, aside)?;
        }
        Ok(())
    }
}

impl Id {
    fn name(&self) -> String {
        [self.kind, &self.target, &self.subject, &self.more].join(" ")
    }
}

fn stored(key: Hash) -> Hash {
    Hash::of(&[b"why", key.to_string().as_bytes()])
}

fn read(root: &Path, build: &str) -> Option<Record> {
    serde_json::from_slice(&std::fs::read(root.join(layout::WHY).join(build)).ok()?).ok()
}

/// What the last run did for `build` that did anything, or None if there was none.
pub fn last(root: &Path, build: &str) -> Option<Vec<Entry>> {
    Some(read(root, build)?.done)
}
