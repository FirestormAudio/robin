//! Links executables and plugins.
use super::commands::within;
use super::*;
use crate::compiler::{LinkArguments, LinkInput};
use crate::manifest;
use crate::resolve::Library;

/// How often to link again because a file the linker read was being written.
const TRIES: usize = 5;

/// How old Apple's linker finds its inputs, whatever the checkout.
const LINKED: Duration = Duration::from_secs(1_000_000_000);

impl Runner<'_> {
    /// Asks about each link, and reads the linkers. It is the same for links with the same flags. A link of which that
    /// cannot be told is broken, if this run goes on without what is wrong.
    pub(super) fn prepare_links(&self, plan: &mut Planned) -> Result<()> {
        let mut nodes: BTreeMap<(bool, Vec<String>), Vec<usize>> = BTreeMap::new();
        for (i, node) in plan.nodes.iter().enumerate().filter(|(_, n)| n.action == Action::Link && !n.broken) {
            let is_plugin = plan.resolved.library(&node.subject).kind == manifest::Kind::Plugin;
            nodes.entry((is_plugin, plan.link_flags(&node.subject))).or_default().push(i);
        }
        let nodes: Vec<_> = nodes.into_iter().collect();
        // Side by side, since a compiler may have to run for each.
        let found: Vec<Mutex<Option<Result<AboutLink>>>> = nodes.iter().map(|_| Mutex::new(None)).collect();
        let scratch = self.ws.root.join(&self.scratch);
        let ask = |i: usize| {
            let (is_plugin, link_flags) = &nodes[i].0;
            let platform_flags = &plan.resolved.platform_flags;
            let what = Link { is_plugin: *is_plugin, platform_flags, link_flags, inputs: &[], system_libs: &[] };
            *found[i].lock().unwrap() = Some(plan.toolchain.about_link(&what, &self.ws.root, &scratch));
            Ok(Turn::Done(()))
        };
        if let Some(e) = schedule(&vec![vec![]; nodes.len()], self.options.jobs, false, ask).into_iter().next() {
            return Err(e);
        }
        for ((_, nodes), about) in nodes.into_iter().zip(found) {
            let about = about.into_inner().unwrap().expect("it was asked").and_then(|about| {
                if !plan.linkers.contains_key(&about.linker) {
                    let linker = plan.toolchain.linker(&about.linker, &self.ws.root, &self.files, self.cache)?;
                    plan.linkers.insert(about.linker.clone(), linker);
                }
                Ok(about)
            });
            match about {
                Ok(about) => {
                    for i in nodes {
                        plan.links.insert(plan.nodes[i].subject.clone(), about.clone());
                    }
                }
                Err(e) => {
                    self.go_on_without(e)?;
                    nodes.into_iter().for_each(|i| plan.nodes[i].broken = true);
                }
            }
        }
        Ok(())
    }

    /// Links `node`'s inputs, in their order, into an executable or a plugin.
    pub(super) fn link(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let name = &node.subject;
        let about_link = &plan.links[name];
        let linker = &plan.linkers[&about_link.linker];
        // Named by their contents, so that no other build changes them, and the same in every checkout.
        let program = plan.resolved.library(name);
        let (mut objects, mut thin, mut listed) = (Vec::new(), Vec::new(), Vec::new());
        for (input, from) in inputs.iter().zip(&node.deps) {
            let (blob, ending) = match (input.archive, input.object) {
                (Some(archive), _) => (archive, "a"),
                (None, object) => (object.expect("a link's inputs are objects and archives"), "o"),
            };
            let library = &plan.nodes[*from].library;
            let is_thin = !input.members.is_empty();
            let path = match is_thin {
                true => layout::listed(blob, &plan.resolved.library(library).output),
                false => layout::link_input(blob, ending),
            };
            let whole = input.archive.is_some() && is_whole(plan, program, library);
            listed.push(LinkInput { path: path.clone(), whole });
            match is_thin {
                true => thin.push((input, path)),
                false => objects.push((blob, path)),
            }
        }
        let parts: Vec<_> = std::iter::once(program).chain(plan.resolved.linked(name)).collect();

        let system: Vec<&str> = parts.iter().flat_map(|p| &p.system_libs).map(|l| l.as_str()).collect();
        let what = Link {
            is_plugin: program.kind == manifest::Kind::Plugin,
            platform_flags: &plan.resolved.platform_flags,
            link_flags: &plan.link_flags(name),
            inputs: &listed,
            system_libs: &system,
        };
        let LinkArguments { flags, all: args } = plan.toolchain.link_arguments(&what, linker);

        let mut flag_files = self.named_files(flags::may_read(&flags));
        flag_files.extend(about_link.hidden_files.iter().cloned());

        let mut key = Key::new("link 2");
        key.add(plan.toolchain.id);
        key.add(linker.id);
        key.add(name);
        args.iter().for_each(|a| key.add(a));
        let key = self.with_files(key.finish(), &flag_files)?;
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
            about.add("the linker", linker.id);
            about.add("the list of system libraries", system.join(" "));
            self.add_inputs(&mut about, plan, node, inputs);
            for path in &flag_files {
                about.file(path, self.files.hash(path)?);
            }
            self.begin(&id, &about);
            self.place_inputs(&objects)?;
            for (input, path) in &thin {
                self.place_archive(input, path)?;
            }
            let mut tries = 0;
            let (made, peak) = loop {
                match self.run_link(plan, name, &args).map_err(explain)? {
                    Some(done) => break done,
                    None if tries == TRIES => fail!("{what}: the files it reads keep changing; build again"),
                    None => tries += 1,
                }
                std::thread::sleep(Duration::from_millis(30));
            };
            self.check_unchanged(flag_files.iter())?;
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
        // One that comes to be there, even during the link, could be found first.
        let absent = candidates(args).into_iter().filter(|path| !root.join(path).exists()).collect();
        let linking = plan.toolchain.link(args, &aside, root);
        let start = SystemTime::now();
        let (done, said) = self.run(&linking.cmd, &format!("link {name}"))?;

        let listed = std::fs::read(root.join(&linking.list))
            .map_err(|e| Error(format!("the link of {name} listed no files: {e}")))?;
        let read = plan.toolchain.read_link_list(&listed);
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
        let outputs = vec![(name.to_string(), self.cache.put_file(&root.join(&linking.output))?)];
        for file in [linking.output, linking.list] {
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
