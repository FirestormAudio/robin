//! Links executables and plugins.
use super::commands::within;
use super::*;
use crate::manifest;
use crate::resolve::Library;

/// How often to link again because a file the linker read was being written.
const TRIES: usize = 5;

/// How old Apple's linker finds its inputs, whatever the checkout.
const LINKED: Duration = Duration::from_secs(1_000_000_000);

impl Runner<'_> {
    /// Links `node`'s inputs, in their order, into an executable or a plugin.
    pub(super) fn link(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let name = &node.subject;
        let (linker, linker_id) = plan.linker.as_ref().expect("found if anything is linked");
        // Named by their contents, so that no other build changes them, and the same in every checkout.
        let program = plan.resolved.library(name);
        let (mut objects, mut listed) = (Vec::new(), Vec::new());
        for (input, from) in inputs.iter().zip(&node.deps) {
            let (blob, ending) = match (input.archive, input.object) {
                (Some(archive), _) => (archive, "a"),
                (None, object) => (object.expect("a link's inputs are objects and archives"), "o"),
            };
            let path = layout::link_input(blob, ending);
            match input.archive {
                Some(_) if is_whole(plan, program, &plan.nodes[*from].library) => listed.extend(whole(&path)),
                _ => listed.push(path.clone()),
            }
            objects.push((blob, path));
        }
        let parts: Vec<_> = std::iter::once(program).chain(plan.resolved.linked(name)).collect();

        let mut args = plan.toolchain.base_flags.clone();
        args.extend(plan.resolved.platform_flags.iter().cloned());
        // Those are for compiling, and a link has no use for many of them.
        args.extend(["-Wno-unused-command-line-argument".to_string(), format!("--ld-path={linker}")]);
        if program.kind == manifest::Kind::Plugin {
            args.push(if cfg!(target_os = "macos") { "-bundle" } else { "-shared" }.into());
        }
        args.extend(plan.resolved.link_flags.iter().cloned());
        args.extend(parts.iter().flat_map(|p| &p.link_flags).cloned());
        let flags = args.clone();
        args.extend(listed);
        args.extend(parts.iter().flat_map(|p| &p.system_libs).map(|l| format!("-l{l}")));

        let mut key = Key::new("link 2");
        key.add(plan.toolchain.id);
        key.add(linker_id);
        key.add(name);
        args.iter().for_each(|a| key.add(a));
        let key = self.with_flag_files(key.finish(), &flags)?;
        let what = format!("link {name}");
        // Apple's debugger finds the debug information in them, whoever linked the program.
        if cfg!(target_os = "macos") {
            self.place_inputs(&objects)?;
        }
        let explain = |e: Error| {
            if program.kind == manifest::Kind::Plugin && e.0.contains("recompile with -fPIC") {
                let how = "compile all of it with `-fPIC`, for example in the platform's `flags`";
                return Error(format!("{e}\na plugin can be loaded anywhere, and some of its code cannot: {how}"));
            }
            e
        };
        let known = || self.recorded(key, &what);
        let id = self.id(plan, "link", node);
        let run = || {
            let mut about = why::Parts::new(&flags);
            about.add("the toolchain", plan.toolchain.id);
            about.add("the linker", linker_id);
            let system: Vec<&str> = parts.iter().flat_map(|p| &p.system_libs).map(|l| l.as_str()).collect();
            about.add("the list of system libraries", system.join(" "));
            self.add_inputs(&mut about, plan, node, inputs);
            for path in self.flag_files(&flags) {
                about.file(&path, self.files.hash(&path)?);
            }
            self.begin(&id, &about);
            self.place_inputs(&objects)?;
            let mut tries = 0;
            let (made, peak) = loop {
                match self.run_link(plan, name, &args).map_err(explain)? {
                    Some(done) => break done,
                    None if tries == TRIES => fail!("{what}: the files it reads keep changing; build again"),
                    None => tries += 1,
                }
                std::thread::sleep(Duration::from_millis(30));
            };
            self.check_unchanged(self.flag_files(&flags).iter())?;
            self.show(key, &what, &made.said);
            self.record(key, made.clone())?;
            about.found(&made.deps, &made.absent);
            self.journal.made(key, &about);
            self.note("link", node);
            Ok((made, peak))
        };
        let made = match self.once(key, &["link", name], LARGE, known, run)? {
            Turn::Done(made) => made,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        self.journal.is(&id, key);
        self.place_program(plan, program, made.outputs[0].1)?;
        Ok(Turn::Done(Made::default()))
    }

    /// Adds what is linked to `parts`.
    pub(super) fn add_inputs(&self, parts: &mut why::Parts, plan: &Planned, node: &Node, inputs: &[Made]) {
        for (input, from) in inputs.iter().zip(&node.deps) {
            let from = &plan.nodes[*from];
            match (input.archive, input.object) {
                (Some(archive), _) => parts.add(format!("library {}", from.library), archive),
                (None, Some(object)) => parts.object(&from.subject, object),
                (None, None) => {}
            }
        }
    }

    fn place_inputs(&self, objects: &[(Hash, String)]) -> Result<()> {
        for (blob, path) in objects {
            self.place(*blob, path)?;
            // Apple's linker writes down how old they are, and its debugger wants them to stay so.
            if cfg!(target_os = "macos") {
                let file = self.ws.root.join(path);
                let linked = SystemTime::UNIX_EPOCH + LINKED;
                let failed = |e| Error(format!("cannot set the time of {path}: {e}"));
                if std::fs::metadata(&file).and_then(|about| about.modified()).map_err(failed)? != linked {
                    let file = std::fs::File::options().write(true).open(&file).map_err(failed)?;
                    file.set_modified(linked).map_err(failed)?;
                    self.files.forget(path);
                }
            }
        }
        Ok(())
    }

    /// None if a file it read changed at the time.
    fn run_link(&self, plan: &Planned, name: &str, args: &[String]) -> Result<Option<(Generated, u64)>> {
        let root = &self.ws.root;
        let aside = format!("{}/{}", self.scratch, self.cache.scratch_name());
        let (out, list) = (format!("{aside}.out"), format!("{aside}.d"));
        let mut args = args.to_vec();
        // One that comes to be there, even during the link, could be found first.
        let absent = candidates(&args).into_iter().filter(|path| !root.join(path).exists()).collect();
        if cfg!(target_os = "macos") {
            // The debug information names the objects, which should not depend on the checkout.
            args.extend([format!("-Wl,-dependency_info,{list}"), "-Wl,-oso_prefix,.".into()]);
        } else {
            args.push(format!("-Wl,--dependency-file={list}"));
        }
        args.extend(["-o".to_string(), out.clone()]);
        let start = SystemTime::now();
        let program = plan.toolchain.clang.clone();
        let cmd = Cmd { program, args, cwd: root.clone(), env: Default::default(), long: Long::File };
        let (done, said) = self.run(&cmd, &format!("link {name}"))?;

        let listed =
            std::fs::read(root.join(&list)).map_err(|e| Error(format!("the link of {name} listed no files: {e}")))?;
        let read = if cfg!(target_os = "macos") {
            parse_dependency_info(&listed)
        } else {
            parse_depfile(&String::from_utf8_lossy(&listed))
        };
        let mut deps: Vec<(String, Hash)> = Vec::new();
        for path in read {
            let path = files::normal(&within(root, &path));
            // The key has Robin's own inputs already.
            if [layout::LINK, layout::TMP].iter().any(|own| files::inside(&path, own).is_some())
                || !root.join(&path).is_file()
            {
                continue;
            }
            let Some(hash) = self.files.hash_read(&path, start)? else {
                self.check_unchanged([&path].into_iter().filter(|p| self.files.is_known(p)))?;
                return Ok(None);
            };
            deps.push((path, hash));
        }
        deps.sort();
        deps.dedup();
        let outputs = vec![(name.to_string(), self.cache.put_file(&root.join(&out))?)];
        for file in [out, list] {
            let _ = std::fs::remove_file(root.join(file));
        }
        Ok(Some((Generated { deps, absent, outputs, said }, done.peak_bytes)))
    }

    /// Puts a program where its contents name the folder, so that a build meanwhile does not change what a test runs,
    /// and in the folder of outputs, as the same file if the disk can do that.
    fn place_program(&self, plan: &Planned, program: &Library, blob: Hash) -> Result<()> {
        let (root, name) = (&self.ws.root, &program.name);
        let own = format!("{}/{}", layout::by_contents(layout::RUN, blob), program.output);
        self.place(blob, &own)?;
        files::make_executable(&root.join(&own))?;
        self.programs.lock().unwrap().insert((plan.build.clone(), name.clone()), own.clone());

        let path = self.output(&plan.build, &program.output, name);
        if !self.files.hash(&path).is_ok_and(|there| there == blob) {
            self.files.forget(&path);
            let to = root.join(&path);
            let aside = root.join(&self.scratch).join(self.cache.scratch_name());
            let linked = std::fs::create_dir_all(to.parent().expect("it is in a folder"))
                .and_then(|()| std::fs::hard_link(root.join(&own), &aside))
                .and_then(|()| files::replace(&aside, &to));
            if linked.is_err() {
                self.copy_out(blob, &to)?;
            }
        }
        files::make_executable(&root.join(path))
    }
}

/// Whether `program` gets every object of `library`, or of the original if that is a variant.
pub(super) fn is_whole(plan: &Planned, program: &Library, library: &str) -> bool {
    let original = plan.resolved.library(library).variant_of.as_deref();
    program.whole.iter().any(|whole| whole == library || Some(whole.as_str()) == original)
}

/// The arguments that link every object of the archive at `path`.
fn whole(path: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        return vec![format!("-Wl,-force_load,{path}")];
    }
    vec!["-Wl,--whole-archive".into(), path.into(), "-Wl,--no-whole-archive".into()]
}

/// The files in the folders of `args`' `-L` that could be a library of its `-l`.
fn candidates(args: &[String]) -> Vec<String> {
    let parts = flags::parts(args);
    let values = |short: &str, long: &[&str]| -> Vec<&str> {
        let mut found = Vec::new();
        let mut parts = parts.iter();
        while let Some(part) = parts.next() {
            let named = long.iter().find_map(|long| part.trim_start_matches('-').strip_prefix(long));
            match named.filter(|rest| part.starts_with('-') && (rest.is_empty() || rest.starts_with('='))) {
                Some("") => found.extend(parts.next()),
                Some(value) => found.push(&value[1..]),
                None => match part.strip_prefix(short) {
                    Some("") => found.extend(parts.next()),
                    Some(value) => found.push(value),
                    None => {}
                },
            }
        }
        found
    };
    let names: Vec<String> = values("-l", &["library"])
        .iter()
        .flat_map(|name| match name.strip_prefix(':') {
            Some(file) => vec![file.to_string()],
            None => ["so", "a", "dylib", "tbd"].iter().map(|ending| format!("lib{name}.{ending}")).collect(),
        })
        .collect();
    values("-L", &["library-path", "library-directory"])
        .iter()
        .flat_map(|folder| names.iter().map(move |name| format!("{folder}/{name}")))
        .collect()
}

/// The files Apple's linker says it read. Each record is a byte that tells its kind, a path and a zero.
fn parse_dependency_info(bytes: &[u8]) -> Vec<String> {
    const READ: u8 = 0x10;
    let records = bytes.split(|b| *b == 0).filter_map(|record| record.split_first());
    records.filter(|(kind, _)| **kind == READ).map(|(_, path)| String::from_utf8_lossy(path).into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dependency_info() {
        let text = b"\x00ld-1200\0\x10/usr/lib/a.dylib\0\x11/none/b.dylib\0\x10m.o\0\x40out\0";
        assert_eq!(parse_dependency_info(text), ["/usr/lib/a.dylib", "m.o"]);
    }
}
