//! Compiles sources to objects and BMIs.
use super::*;
use crate::compiler::{Compile, Compiling};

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
        let key = self.with_flag_files(&plan.toolchain, key.finish(), &args)?;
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
            for path in self.flag_files(&plan.toolchain, &args)? {
                parts.file(&path, self.files.hash(&path)?);
            }
            self.begin(&id, &parts);
            let (compiled, peak) = self.run_compile(plan, node, scan, &args, &modules, bmi_only)?;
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
        args: &[String],
        modules: &BTreeMap<String, Hash>,
        bmi_only: bool,
    ) -> Result<(Compiled, u64)> {
        let (toolchain, root) = (&plan.toolchain, &self.ws.root);
        for bmi in modules.values() {
            self.place(*bmi, &toolchain.compiler.bmi(*bmi))?;
        }
        let what = Compile {
            args,
            source: &node.subject,
            language: node.language,
            object: !bmi_only,
            provides: scan.provides.as_deref(),
            modules,
        };
        let aside = format!("{}/{}", self.scratch, self.cache.scratch_name());
        let compiling = toolchain.compile(&what, &aside, root)?;
        let mut flag_files = self.named_files(flags::may_read(&compiling.cmd.args));
        flag_files.extend(self.hidden_files(toolchain, args)?);
        let ran = self.run(&compiling.cmd, &format!("{} {}", if bmi_only { "bmi" } else { "compile" }, node.subject));
        let (done, said) = ran.map_err(|e| {
            match toolchain.compiler.compile_hint(&e.0, &node.subject, &self.batched(&node.subject)) {
                Some(hint) => Error(format!("{e}\n{hint}")),
                None => e,
            }
        })?;
        self.check_reads(toolchain, &node.subject, &compiling, scan)?;
        self.check_unchanged(scan.deps.iter().map(|(path, _)| path).chain(&flag_files))?;
        let Compiling { object, bmi, depfile, own, .. } = compiling;
        if let Some(bmi) = &bmi {
            toolchain.finish_bmi(&root.join(bmi)).map_err(|e| Error(format!("{}: {e}", node.subject)))?;
        }
        let keep = |path: &Option<String>| path.as_ref().map(|path| self.cache.put_file(&root.join(path))).transpose();
        let compiled = Compiled { object: keep(&object)?, bmi: keep(&bmi)?, said };
        for file in [object, bmi, depfile].into_iter().flatten().chain(own) {
            let _ = std::fs::remove_file(root.join(file));
        }
        Ok((compiled, done.peak_bytes))
    }

    /// The key was made from the files the scan read, so a compile that read any other has no right to it.
    fn check_reads(&self, toolchain: &Toolchain, source: &str, compiling: &Compiling, scan: &Scan) -> Result<()> {
        let Some(depfile) = &compiling.depfile else { return Ok(()) };
        let listed = std::fs::read_to_string(self.ws.root.join(depfile))
            .map_err(|e| Error(format!("the compile of {source} listed no files: {e}")))?;
        let inputs = scan.deps.iter().map(|(path, _)| path);
        let known: HashSet<String> = inputs.chain(&compiling.own).map(|path| files::normal(path)).collect();
        let is_bmi = |path: &str| path.ends_with(&format!(".{}", toolchain.compiler.bmi_ending()));
        let real = |path: &str| std::fs::canonicalize(self.ws.root.join(path)).ok();
        for path in toolchain.read_list(&listed) {
            if known.contains(&files::normal(&path)) || is_bmi(&path) {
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
