//! Reads a build database as another program would, knowing nothing but the file.
use crate::common::{Space, stderr};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Output};

pub fn write(s: &Space, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["compdb", "-C"]).arg(&s.root).args(args).arg("--build-database");
    command.env("ROBIN_CACHE", &s.cache).output().unwrap()
}

pub struct Database(pub Value);

pub fn texts(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|text| text.as_str().unwrap()).collect()
}

impl Database {
    pub fn read(s: &Space) -> Database {
        Database(serde_json::from_str(&s.read("build_database.json")).unwrap())
    }

    /// What `robin compdb` writes for `args`, if all goes well.
    pub fn of(s: &Space, args: &[&str]) -> Database {
        let out = write(s, args);
        assert!(out.status.success(), "{}", stderr(&out));
        let database = Database::read(s);
        database.check();
        database
    }

    pub fn sets(&self) -> &Vec<Value> {
        self.0["sets"].as_array().unwrap()
    }

    pub fn names(&self) -> Vec<&str> {
        self.sets().iter().map(|set| set["name"].as_str().unwrap()).collect()
    }

    pub fn set(&self, name: &str) -> &Value {
        let found = self.sets().iter().find(|set| set["name"] == name);
        found.unwrap_or_else(|| panic!("no set {name} in {:?}", self.names()))
    }

    /// The units that can provide a module to those of `set`, by the module.
    fn seen<'d>(&'d self, set: &'d Value) -> Vec<(&'d String, &'d Value)> {
        let others = texts(&set["visible-sets"]).into_iter().map(|name| self.set(name));
        let units = |set: &'d Value| set["translation-units"].as_array().unwrap();
        let public = others.flat_map(units).filter(|unit| unit["private"] == false);
        let all = units(set).iter().chain(public);
        all.flat_map(|unit| unit["provides"].as_object().unwrap().keys().map(move |module| (module, unit))).collect()
    }

    /// That each import is of one module, that no set sees two of a family, and that there is nothing the paper does
    /// not have.
    fn check(&self) {
        let has_only = |value: &Value, keys: &[&str]| {
            let found: Vec<&String> =
                value.as_object().unwrap().keys().filter(|k| !keys.contains(&k.as_str())).collect();
            assert!(found.is_empty(), "{found:?}");
        };
        has_only(&self.0, &["version", "revision", "sets"]);
        assert_eq!((&self.0["version"], &self.0["revision"]), (&1.into(), &0.into()));
        assert_eq!(self.names().iter().collect::<BTreeSet<_>>().len(), self.sets().len(), "{:?}", self.names());
        for set in self.sets() {
            has_only(set, &["name", "family-name", "visible-sets", "baseline-arguments", "translation-units"]);
            let name = &set["name"];
            let families: Vec<&str> =
                texts(&set["visible-sets"]).iter().map(|n| self.set(n)["family-name"].as_str().unwrap()).collect();
            assert_eq!(families.iter().collect::<BTreeSet<_>>().len(), families.len(), "{name} sees {families:?}");
            assert!(!texts(&set["visible-sets"]).contains(&name.as_str().unwrap()), "{name} lists itself");
            let seen = self.seen(set);
            for unit in set["translation-units"].as_array().unwrap() {
                let keys =
                    ["source", "language", "arguments", "local-arguments", "work-directory", "object", "private"];
                has_only(unit, &[&keys[..], &["provides", "requires"]].concat());
                for module in texts(&unit["requires"]) {
                    let count = seen.iter().filter(|(provided, _)| *provided == module).count();
                    assert_eq!(count, 1, "providers of {module} for {} in {name}", unit["source"]);
                }
                // A C source has no use for what is only for C++.
                if unit["language"] != "c++" {
                    continue;
                }
                let arguments = texts(&unit["arguments"]);
                let mut listed = [texts(&set["baseline-arguments"]), texts(&unit["local-arguments"])].concat();
                assert!(listed.iter().all(|argument| arguments.contains(argument)), "{listed:?} {arguments:?}");
                // The rest is about this one source: what it is, where it goes and where its imports are.
                listed.extend(["-x", "c++-module"]);
                let rest = arguments[1..arguments.len() - 4].iter().filter(|a| !listed.contains(a));
                let rest: Vec<_> = rest.filter(|a| !a.starts_with("-fmodule-file=")).collect();
                assert!(rest.is_empty(), "{rest:?} of {} is in no list", unit["source"]);
            }
        }
    }

    /// Makes every object and BMI that the file names, each module before those that import it. It takes the BMIs from
    /// where the file says that each module's provider has it, and their arguments from the sets.
    pub fn compile_all(&self) {
        for unit in self.sets().iter().flat_map(|set| set["translation-units"].as_array().unwrap()) {
            for bmi in unit["provides"].as_object().unwrap().values() {
                let path = Path::new(unit["work-directory"].as_str().unwrap()).join(bmi.as_str().unwrap());
                assert!(path.is_file(), "{} is not there", path.display());
                let _ = std::fs::remove_file(path);
            }
        }
        let mut done = BTreeMap::new();
        for set in self.sets() {
            for unit in set["translation-units"].as_array().unwrap() {
                self.compile(set, unit, &mut done);
            }
        }
    }

    /// Returns the BMIs that the unit's importers need: its own, and those of all that it imports.
    fn compile(
        &self,
        set: &Value,
        unit: &Value,
        done: &mut BTreeMap<String, BTreeMap<String, String>>,
    ) -> BTreeMap<String, String> {
        let key = format!("{} {}", set["name"], unit["source"]);
        if let Some(modules) = done.get(&key) {
            return modules.clone();
        }
        let seen = self.seen(set);
        let mut modules = BTreeMap::new();
        for module in texts(&unit["requires"]) {
            let provider = seen.iter().find(|(provided, _)| *provided == module).unwrap().1;
            let own =
                |set: &&Value| set["translation-units"].as_array().unwrap().iter().any(|u| std::ptr::eq(u, provider));
            modules.extend(self.compile(self.sets().iter().find(own).unwrap(), provider, done));
        }
        let folder = unit["work-directory"].as_str().unwrap();
        let run = |arguments: Vec<String>| {
            let program = Path::new(folder).join(&arguments[0]);
            let out = Command::new(program).args(&arguments[1..]).current_dir(folder).output().unwrap();
            assert!(out.status.success(), "{key}: {arguments:?}\n{}", stderr(&out));
        };
        let own = |list: &Value| -> Vec<String> { texts(list).into_iter().map(String::from).collect() };
        // The BMI by the arguments that a tool would put together, the object by the whole command.
        for (module, bmi) in unit["provides"].as_object().unwrap() {
            let mut arguments = vec![texts(&unit["arguments"])[0].to_string()];
            arguments.extend(own(&set["baseline-arguments"]));
            arguments.extend(own(&unit["local-arguments"]));
            let (source, bmi) = (unit["source"].as_str().unwrap(), bmi.as_str().unwrap());
            arguments.extend(["-x", "c++-module", "--precompile", source, "-o", bmi].map(String::from));
            arguments.extend(modules.iter().map(|(name, bmi)| format!("-fmodule-file={name}={bmi}")));
            run(arguments);
            modules.insert(module.clone(), bmi.into());
        }
        run(own(&unit["arguments"]));
        assert!(Path::new(folder).join(unit["object"].as_str().unwrap()).is_file(), "{key}");
        done.insert(key, modules.clone());
        modules
    }
}
