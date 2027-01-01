//! Gets a build ready to run: runs its commands, scans its sources and orders its actions.
use super::commands::Commands;
use super::*;
use crate::compiler::Compiler;

impl Runner<'_> {
    pub(super) fn plan(&self, request: &Request) -> Result<Planned> {
        let mut resolved = request.resolved.clone();
        let toolchain = toolchain::open(self.ws, &resolved.toolchain, &self.files, self.cache)?;
        for flags in [&resolved.platform_flags, &resolved.link_flags] {
            toolchain.refuse_flags(flags).map_err(|e| Error(format!("build `{}`: {e}", resolved.build)))?;
        }
        let pool: BTreeSet<String> =
            graph::reachable(&resolved, &request.targets).into_iter().map(String::from).collect();
        resolved.libraries.retain(|l| pool.contains(&l.name) || !uses_commands(l));

        // Commands run first: their outputs may be sources, headers, or `std` itself.
        let mut commands = Commands {
            runner: self,
            resolved: &resolved,
            toolchain: &toolchain,
            made: BTreeMap::new(),
            failed: BTreeMap::new(),
        };
        let mut libraries = resolved.libraries.clone();
        for library in &mut libraries {
            // `src/**` finds headers too. Those are read by whoever includes them.
            library.units.retain(|u| !files::is_header(&u.source));
        }
        for unit in libraries.iter_mut().flat_map(|l| &mut l.units) {
            let mut fill = || -> Result<()> {
                unit.source = commands.fill(&unit.source)?;
                for flag in unit.context_flags.iter_mut().chain(&mut unit.local_flags) {
                    *flag = commands.fill(flag)?;
                    refuse_indirect(flag).map_err(|e| Error(format!("library `{}`: {e}", unit.library)))?;
                }
                let refused = [&unit.context_flags, &unit.local_flags].map(|flags| toolchain.refuse_flags(flags));
                let refused = refused.into_iter().collect::<Result<()>>();
                refused.map_err(|e| Error(format!("library `{}`: {e}", unit.library)))
            };
            if let Err(e) = fill() {
                self.go_on_without(e)?;
                unit.broken = true;
            }
            if Language::of(&unit.source).is_none() {
                fail!("{} (library `{}`): this is not a C++, C or assembly source", unit.source, unit.library);
            }
        }
        for library in libraries.iter().filter(|l| pool.contains(&l.name)) {
            // Compilers say nothing of a folder that is not there. One in a command's outputs is that command's affair.
            let missing = |dir: &&String| !dir.contains('{') && !self.ws.root.join(dir).is_dir();
            if let Some(dir) = library.include_dirs.iter().find(missing) {
                fail!(
                    "{}: {} `{}`: there is no folder `{dir}` to include from",
                    library.file,
                    library.kind,
                    library.name
                );
            }
        }
        for library in &mut libraries {
            if let Some(size) = library.unity {
                library.units =
                    self.batch(toolchain.compiler, &library.name, std::mem::take(&mut library.units), size)?;
            }
            let mut fill = || -> Result<()> {
                for flag in library.link_flags.iter_mut() {
                    *flag = commands.fill(flag)?;
                    refuse_indirect(flag).map_err(|e| Error(format!("{} `{}`: {e}", library.kind, library.name)))?;
                }
                let refused = toolchain.refuse_flags(&library.link_flags);
                refused.map_err(|e| Error(format!("{} `{}`: {e}", library.kind, library.name)))
            };
            if let Err(e) = fill() {
                self.go_on_without(e)?;
                library.broken = true;
            }
        }
        let everywhere = toolchain.base_flags.iter().chain(&resolved.platform_flags).chain(&resolved.link_flags);
        for flag in everywhere {
            refuse_indirect(flag).map_err(|e| Error(format!("build `{}`: {e}", resolved.build)))?;
        }
        let mut common = Common { all: toolchain.base_flags.clone(), ..Common::default() };
        let mut std_outputs = Vec::new();
        if let Some(std) = &resolved.std {
            if let Some(command) = &std.command {
                let folder = commands.folder(command)?;
                std_outputs = resolved.commands[command].outputs.iter().map(|o| format!("{folder}/{o}")).collect();
            }
            for folder in &std.include_dirs {
                common.cxx.extend(["-isystem".to_string(), commands.fill(folder)?]);
            }
            if let Some(header) = &std.include_first {
                common.cxx.extend(["-include".to_string(), commands.fill(header)?]);
            }
            common.module_unit.extend(std.module_unit_defines.iter().map(|d| format!("-D{d}")));
        }
        resolved.libraries = libraries;

        let std = std_provider::find(&resolved, &toolchain, &self.ws.root, self.cache, &std_outputs)?;
        let scratch = self.ws.root.join(&self.scratch);
        let everywhere: Vec<String> = toolchain.base_flags.iter().chain(&resolved.platform_flags).cloned().collect();
        let system = self.search_folders(&toolchain, everywhere)?;
        let scanner = Scanner {
            toolchain: &toolchain,
            files: &self.files,
            cache: self.cache,
            root: &self.ws.root,
            scratch: &scratch,
            system: &system,
            asked: Mutex::default(),
        };
        let mut scan_all = |wanted: &[Wanted]| -> Result<Vec<Scan>> {
            let found: Vec<Mutex<Option<Scan>>> = wanted.iter().map(|_| Mutex::new(None)).collect();
            let one = |i: usize| -> Result<Turn<()>> {
                let Unit { source, language, local_flags, .. } = wanted[i].unit;
                let flags = wanted[i].context_flags.iter().chain(local_flags);
                let args = self.arguments(&toolchain, &common, *language, source, flags)?;
                let flag_files = self.flag_files(&toolchain, &args)?;
                let key = self.with_files(scanner.key(&args, source)?, &flag_files)?;
                let run = || {
                    let done = scanner.scan(key, &args, source, &flag_files)?;
                    self.scans.fetch_add(1, Ordering::Relaxed);
                    Ok(done)
                };
                // One that was wrong is made again, and the new one is then found first.
                let distrusted = self.distrusted.lock().unwrap().contains(source.as_str());
                let known = || if distrusted { None } else { scanner.known(key, &args) };
                Ok(match self.once(key, &["scan", source], SMALL, known, run)? {
                    Turn::Done(scan) => {
                        // It may be scanned for several sets of flags, and say the same each time.
                        self.show(Hash::of_bytes(scan.said.as_bytes()), &format!("scan {source}"), &scan.said);
                        *found[i].lock().unwrap() = Some(scan);
                        Turn::Done(())
                    }
                    Turn::Claimed => Turn::Claimed,
                    Turn::Full => Turn::Full,
                })
            };
            let one = |i: usize| {
                let done = if wanted[i].unit.broken { None } else { Some(one(i)) };
                match done {
                    Some(Err(e)) => self.go_on_without(e)?,
                    Some(done) => return done,
                    None => {}
                }
                let failed = Some(self.look(&wanted[i].unit.source).map_or(true, |look| look.is_module_unit));
                *found[i].lock().unwrap() = Some(Scan { failed, ..Scan::default() });
                Ok(Turn::Done(()))
            };
            let failures = schedule(&vec![vec![]; wanted.len()], self.options.jobs, false, one);
            match failures.into_iter().next() {
                Some(e) => Err(e),
                None => Ok(found.into_iter().map(|scan| scan.into_inner().unwrap().expect("it was scanned")).collect()),
            }
        };
        let importer = |source: &str, module: &str| self.importer(source, module);
        let asks = graph::Asks { importer: &importer, problems: self.problems.as_ref(), missing: &self.missing };
        let nodes = graph::plan(toolchain.id, &resolved, &request.targets, &std, &mut scan_all, &asks)?;
        let build = resolved.build.clone();
        Ok(Planned {
            build,
            toolchain,
            common,
            nodes,
            links: BTreeMap::new(),
            linkers: BTreeMap::new(),
            resolved,
            wanted: request.targets.clone(),
            products: request.products.clone(),
        })
    }

    /// Puts the C++ units of a library in batches of `size`, in their order and after those that have to stay by
    /// themselves. Each batch is a file that includes its sources.
    fn batch(&self, compiler: Compiler, library: &str, units: Vec<Unit>, size: usize) -> Result<Vec<Unit>> {
        let (mut alone, mut together) = (Vec::new(), Vec::new());
        for unit in units {
            let joins = unit.language == Language::Cxx && !unit.special && !unit.broken;
            let joins = joins
                && match self.look(&unit.source) {
                    // Its scan will say what is wrong with it.
                    Err(_) if self.problems.is_some() => false,
                    // A module's declaration has to come first in its file. The headers of the next source in the
                    // batch would come after the imports of this one.
                    look => {
                        let look = look?;
                        !look.is_module_unit && (compiler.reads_headers_after_imports() || !look.has_import)
                    }
                };
            if joins { together.push(unit) } else { alone.push(unit) }
        }
        for (number, batch) in together.chunks(size).enumerate() {
            let text: String = batch.iter().map(|unit| format!("#include \"{}\"\n", unit.source)).collect();
            let folder = layout::by_contents(layout::GEN, Hash::of_bytes(text.as_bytes()));
            let source = format!("{folder}/{library}_unity_{number}.cpp");
            let path = self.ws.root.join(&source);
            if !std::fs::read(&path).is_ok_and(|there| there == text.as_bytes()) {
                self.files.forget(&source);
                let aside = self.ws.root.join(&self.scratch).join(self.cache.scratch_name());
                files::write_whole(&path, text.as_bytes(), &aside)?;
            }
            layout::used(&path);
            // The sources are named from the root. It comes last, so that it hides no header.
            let mut unit = Unit { source, ..batch[0].clone() };
            unit.local_flags.push("-I.".into());
            alone.push(unit);
        }
        Ok(alone)
    }

    /// The sources in the batch that `source` is. None if it is something else.
    pub(super) fn batched(&self, source: &str) -> Vec<String> {
        if files::inside(source, layout::GEN).is_none() {
            return vec![];
        }
        // A file that a command made may be there too, but has more in it.
        let list = std::fs::read_to_string(self.ws.root.join(source)).unwrap_or_default();
        list.lines().map(|line| included(line).map(String::from)).collect::<Option<_>>().unwrap_or_default()
    }

    /// Which source imports `module`, as messages name it: of a batch, those in it that do.
    fn importer(&self, source: &str, module: &str) -> String {
        if files::inside(source, layout::GEN).is_none() {
            return source.into();
        }
        let read = |path: &str| std::fs::read_to_string(self.ws.root.join(path)).unwrap_or_default();
        let list = read(source);
        let all: Vec<&str> = list.lines().filter_map(included).collect();
        let named: Vec<&str> = all.iter().filter(|s| imports(&read(s), module)).copied().collect();
        match (named.as_slice(), all.as_slice()) {
            ([], []) => source.into(),
            // It is in a header.
            ([], all) => all.join(" or "),
            (named, _) => named.join(" or "),
        }
    }
}

/// The file that a line of a batch includes.
fn included(line: &str) -> Option<&str> {
    line.strip_prefix("#include \"")?.strip_suffix('"')
}

fn uses_commands(library: &crate::resolve::Library) -> bool {
    let flags = library.units.iter().flat_map(|u| u.context_flags.iter().chain(&u.local_flags).chain([&u.source]));
    flags.chain(&library.link_flags).any(|text| text.contains('{'))
}
