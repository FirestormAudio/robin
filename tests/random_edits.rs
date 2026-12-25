//! Makes random edits to a workspace, and after each one compares the build with one that starts from nothing.
mod common;
use common::{Space, stderr};
use std::collections::BTreeMap;
use std::fmt::Write;

const STEPS: usize = 40;
const LIBRARIES: [&str; 3] = ["low", "middle", "high"];

struct Random(u64);

impl Random {
    /// A number below `n`.
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// A module: an interface, perhaps a partition, and an implementation unit.
#[derive(Clone)]
struct Module {
    name: String,
    /// The interface's file name.
    file: String,
    library: usize,
    value: usize,
    inner: usize,
    header: usize,
    imports: Vec<String>,
    partition: Option<usize>,
}

#[derive(Clone)]
struct Project {
    modules: Vec<Module>,
    headers: [usize; 3],
    /// Copies of headers beside a library's sources, which hide the shared ones.
    shadows: BTreeMap<(usize, usize), usize>,
    /// A header that sources ask for with `__has_include`.
    optional: Option<usize>,
    speed: usize,
    define: usize,
    rtti: [bool; 3],
    made: usize,
}

impl Project {
    fn new(random: &mut Random) -> Project {
        let mut project = Project {
            modules: vec![],
            headers: [1, 2, 3],
            shadows: BTreeMap::new(),
            optional: None,
            speed: 1,
            define: 0,
            rtti: [true; 3],
            made: 0,
        };
        (0..7).for_each(|_| project.add(random));
        project
    }

    fn add(&mut self, random: &mut Random) {
        let library = random.below(3);
        let below: Vec<String> = self.modules.iter().filter(|m| m.library <= library).map(|m| m.name.clone()).collect();
        let mut imports: Vec<String> = below.into_iter().filter(|_| random.chance(35)).collect();
        imports.dedup();
        self.made += 1;
        self.modules.push(Module {
            name: format!("m{}", self.made),
            file: format!("m{}", self.made),
            library,
            value: random.below(9),
            inner: random.below(9),
            header: random.below(3),
            imports,
            partition: random.chance(30).then(|| random.below(9)),
        });
    }

    /// Changes something, and says what.
    fn change(&mut self, random: &mut Random) -> String {
        if self.modules.len() < 4 {
            self.add(random);
            return "add a module".into();
        }
        let names: Vec<String> = self.modules.iter().map(|m| m.name.clone()).collect();
        if random.chance(70) && self.modules.iter().any(|m| m.imports.iter().any(|i| !names.contains(i))) {
            self.modules.iter_mut().for_each(|m| m.imports.retain(|i| names.contains(i)));
            return "repair the imports of deleted modules".into();
        }
        let at = random.below(self.modules.len());
        let name = self.modules[at].name.clone();
        match random.below(12) {
            0 | 1 => {
                self.modules[at].value += 1;
                format!("edit the interface of {name}")
            }
            2 | 3 => {
                self.modules[at].inner += 1;
                format!("edit the implementation of {name}")
            }
            4 => {
                self.add(random);
                format!("add m{}", self.made)
            }
            5 => {
                self.modules.remove(at);
                // Now and then something still imports it, and both builds must fail.
                if random.chance(80) {
                    self.modules.iter_mut().for_each(|m| m.imports.retain(|i| *i != name));
                }
                format!("delete {name}")
            }
            6 => {
                self.made += 1;
                self.modules[at].file = format!("f{}", self.made);
                format!("rename the files of {name}")
            }
            7 => {
                self.made += 1;
                let new = format!("n{}", self.made);
                self.modules[at].name = new.clone();
                for import in self.modules.iter_mut().flat_map(|m| &mut m.imports) {
                    if *import == name {
                        *import = new.clone();
                    }
                }
                format!("rename module {name} to {new}")
            }
            8 => {
                let header = random.below(3);
                self.headers[header] += 1;
                format!("edit h{header}.h")
            }
            9 => {
                let key = (random.below(3), random.below(3));
                if self.shadows.remove(&key).is_none() {
                    self.shadows.insert(key, random.below(9));
                }
                format!("shadow h{}.h in {}, or stop", key.1, LIBRARIES[key.0])
            }
            10 => {
                self.optional = if self.optional.is_some() { None } else { Some(random.below(9)) };
                "add or delete optional.h".into()
            }
            _ => match random.below(3) {
                0 => {
                    self.speed = 3 - self.speed;
                    "change -O".into()
                }
                1 => {
                    self.define = random.below(3);
                    "change a define".into()
                }
                _ => {
                    let library = random.below(3);
                    self.rtti[library] = !self.rtti[library];
                    format!("change -frtti of {}", LIBRARIES[library])
                }
            },
        }
    }

    fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        files.insert(
            "robin.toml".into(),
            format!(
                "[toolchain.host]\n{}\n\n[platform.host]\ntoolchain = \"host\"\nflags = [\"-std=c++23\"]\n\n[profile.dev]\nflags = [\"-g\"]\nspeed = [\"-O{}\"]\ndefines = [\"FLAG={}\"]\n\n[build.debug]\nplatform = \"host\"\nprofile = \"dev\"\n",
                common::toolchain(),
                self.speed,
                self.define
            ),
        );
        for (i, library) in LIBRARIES.iter().enumerate() {
            let deps = format!("deps = {:?}\n", &LIBRARIES[..i]);
            let rtti = if self.rtti[i] { "" } else { "flags = [\"-fno-rtti\"]\n" };
            files.insert(
                format!("{library}/robin.toml"),
                format!(
                    "[library.{library}]\nsources = [\"src/**\"]\n{deps}{rtti}public.include_dirs = [\"../target/include\"]\n"
                ),
            );
            files.insert(format!("{library}/src/always.cpp"), format!("int always_{library}() {{ return FLAG; }}\n"));
        }
        for (i, value) in self.headers.iter().enumerate() {
            files.insert(format!("target/include/h{i}.h"), format!("#pragma once\n#define H{i} {value}\n"));
        }
        for ((library, header), value) in &self.shadows {
            files.insert(
                format!("{}/src/h{header}.h", LIBRARIES[*library]),
                format!("#pragma once\n#define H{header} {value}\n"),
            );
        }
        if let Some(value) = self.optional {
            files.insert("target/include/optional.h".into(), format!("#define OPTIONAL {value}\n"));
        }
        for m in &self.modules {
            let (name, header) = (&m.name, m.header);
            let start = format!("{}/src/{}", LIBRARIES[m.library], m.file);
            let mut text = format!("module;\n#include \"h{header}.h\"\nexport module {name};\n");
            if let Some(value) = m.partition {
                writeln!(text, "export import :part;").unwrap();
                let part = format!("export module {name}:part;\nexport constexpr int {name}_part = {value};\n");
                files.insert(format!("{start}-part.cppm"), part);
            }
            m.imports.iter().for_each(|i| writeln!(text, "import {i};").unwrap());
            let sum: String = m.imports.iter().map(|i| format!(" + {i}_value")).collect();
            write!(text, "export constexpr int {name}_value = {} + H{header}{sum};\nexport int {name}();\n", m.value)
                .unwrap();
            files.insert(format!("{start}.cppm"), text);
            files.insert(
                format!("{start}.cpp"),
                format!(
                    "module;\n#if __has_include(\"optional.h\")\n#include \"optional.h\"\n#else\n#define OPTIONAL 0\n#endif\nmodule {name};\nint {name}() {{ return {name}_value + {} + OPTIONAL + FLAG; }}\n",
                    m.inner
                ),
            );
        }
        files
    }
}

/// Makes `space` hold exactly `files`, writing only what differs.
fn sync(space: &Space, before: &BTreeMap<String, String>, files: &BTreeMap<String, String>) {
    for path in before.keys().filter(|p| !files.contains_key(*p)) {
        std::fs::remove_file(space.root.join(path)).unwrap();
    }
    for (path, text) in files.iter().filter(|(path, text)| before.get(*path) != Some(text)) {
        space.put(path, text);
    }
}

fn run(seed: u64) -> usize {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut project = Project::new(&mut random);
    let mut history = vec![project.clone()];
    let space = Space::empty();
    let mut before = BTreeMap::new();
    let mut log = vec!["start".to_string()];
    let mut good = 0;
    for step in 0..STEPS {
        if step > 0 {
            if random.chance(12) {
                project = history[random.below(history.len())].clone();
                log.push("revert".into());
            } else {
                log.push(project.change(&mut random));
            }
            history.push(project.clone());
        }
        let files = project.files();
        sync(&space, &before, &files);
        let clean = Space::empty();
        sync(&clean, &BTreeMap::new(), &files);
        let (ours, wanted) = std::thread::scope(|scope| {
            let clean = scope.spawn(|| clean.try_build(&["debug"]));
            (space.try_build(&["debug"]), clean.join().unwrap())
        });
        let context = || format!("ROBIN_SEED={seed}, step {step}: {log:#?}");
        let both = format!("{}\n--- clean:\n{}", stderr(&ours), stderr(&wanted));
        assert_eq!(ours.status.code(), wanted.status.code(), "{}\n{both}", context());
        if step == 0 {
            assert!(wanted.status.success(), "the first project must build: {both}");
        }
        if !wanted.status.success() {
            println!("step {step}, {}: {}", log.last().unwrap(), stderr(&wanted).lines().next().unwrap_or(""));
        }
        if wanted.status.success() {
            good += 1;
            assert!(space.outputs() == clean.outputs(), "outputs differ; {}", context());
        }
        before = files;
    }
    good
}

#[test]
fn random_edits_match_clean_builds() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let seeds: Vec<u64> = match std::env::var("ROBIN_SEED") {
        Ok(seed) => vec![seed.parse().unwrap()],
        Err(_) => (0..3).map(|i| now * 3 + i).collect(),
    };
    std::thread::scope(|scope| {
        let running: Vec<_> = seeds.iter().map(|seed| (seed, scope.spawn(|| run(*seed)))).collect();
        for (seed, run) in running {
            let good = run.join().unwrap_or_else(|_| panic!("failed; replay with ROBIN_SEED={seed}"));
            println!("ROBIN_SEED={seed}: {good} of {STEPS} steps built");
            assert!(good > STEPS / 2, "too few of the steps of ROBIN_SEED={seed} built");
        }
    });
}
