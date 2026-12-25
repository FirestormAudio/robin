//! Compiles sources to objects and BMIs.
use super::*;

impl Runner<'_> {
    pub(super) fn compile(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let scan = node.scan.as_ref().expect("every source is scanned");
        let mut modules: BTreeMap<String, Hash> = BTreeMap::new();
        for input in inputs {
            modules.extend(input.modules.iter().map(|(name, bmi)| (name.clone(), *bmi)));
        }
        let args = self.arguments(&plan.toolchain, &plan.common, node.language, &node.subject, node.flags.iter())?;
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
        let id = self.id(plan, kind, node);
        let run = || {
            let mut parts = why::Parts::new(&args);
            parts.add("the toolchain", plan.toolchain.id);
            modules.iter().for_each(|(name, bmi)| parts.add(format!("module {name}"), bmi));
            scan.deps.iter().for_each(|(path, hash)| parts.file(path, *hash));
            for path in self.flag_files(&args) {
                parts.file(&path, self.files.hash(&path)?);
            }
            self.begin(&id, &parts);
            let (compiled, peak) = self.run_compile(plan, node, scan, args.clone(), &modules, bmi_only)?;
            self.show(key, &what, &compiled.said);
            self.cache.put(Kind::Actions, key, &compiled)?;
            self.journal.made(key, &parts);
            self.note(kind, node);
            Ok((compiled, peak))
        };
        let about = [kind, &node.subject, &node.context.to_string()];
        let compiled = match self.once(key, &about, LARGE, known, run)? {
            Turn::Done(compiled) => compiled,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        self.journal.is(&id, key);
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
            self.place(*bmi, &layout::bmi(*bmi))?;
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
        let program = plan.toolchain.cxx.clone();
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
}

/// What makes clang take any file for a module's interface.
pub(super) const MODULE: [&str; 2] = ["-x", "c++-module"];

pub(super) fn module_file(name: &str, bmi: Hash) -> String {
    format!("-fmodule-file={name}={}", layout::bmi(bmi))
}
