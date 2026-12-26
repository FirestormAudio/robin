//! The commands that a robin.toml declares.
use super::*;

/// The commands one build has used so far, and the folders their outputs are in.
pub(super) struct Commands<'a> {
    pub runner: &'a Runner<'a>,
    pub resolved: &'a Resolved,
    pub toolchain: &'a Toolchain,
    pub made: BTreeMap<String, String>,
    /// What went wrong with those that failed, if the run goes on without them.
    pub failed: BTreeMap<String, Error>,
}

impl Commands<'_> {
    /// Replaces `{command}` with the folder that command's outputs are in, running it if need be.
    pub fn fill(&mut self, text: &str) -> Result<String> {
        let names = RefCell::new(BTreeSet::new());
        expand(text, |name| {
            if self.resolved.commands.contains_key(name) {
                names.borrow_mut().insert(name.to_string());
            }
            Some(String::new())
        })?;
        for name in &names.into_inner() {
            self.folder(name)?;
        }
        expand(text, |name| Some(self.made.get(name).cloned().unwrap_or(format!("{{{name}}}"))))
    }

    pub fn folder(&mut self, name: &str) -> Result<String> {
        if let Some(e) = self.failed.get(name) {
            return Err(e.clone());
        }
        match self.made.get(name) {
            Some(folder) if !folder.is_empty() => return Ok(folder.clone()),
            Some(_) => fail!("command `{name}` needs its own outputs"),
            None => {}
        }
        self.made.insert(name.into(), String::new());
        let folder = self.run(name).map_err(|e| Error(format!("command `{name}`: {e}")));
        let folder = folder.inspect_err(|e| _ = self.failed.insert(name.into(), e.clone()))?;
        self.made.insert(name.into(), folder.clone());
        Ok(folder)
    }

    fn run(&mut self, name: &str) -> Result<String> {
        self.resolved.check_command(name)?;
        let command = &self.resolved.commands[name];
        let runner = self.runner;
        let mut args = Vec::new();
        for arg in &command.run {
            if arg == "{flags}" {
                args.extend(self.toolchain.base_flags.iter().chain(&self.resolved.platform_flags).cloned());
            } else {
                args.push(self.fill(arg)?);
            }
        }
        let mut inputs = Vec::new();
        for input in &command.inputs {
            let path = self.fill(input)?;
            inputs.push((path.clone(), runner.files.hash(&path)?));
        }

        // Tools count by content; the compiler by the toolchain's identity.
        let mut tools: BTreeMap<&str, PathBuf> = BTreeMap::new();
        for (tool, spec) in &runner.ws.tools {
            if args.iter().any(|a| a.contains(&format!("{{{tool}}}"))) {
                tools.insert(tool, find_tool(tool, &spec.find)?);
            }
        }
        let mut key = Key::new("command 4");
        key.add(name);
        key.add(args.len());
        args.iter().for_each(|a| key.add(a));
        command.outputs.iter().for_each(|o| key.add(o));
        key.add(command.depfile.as_deref().unwrap_or_default());
        for path in tools.values() {
            key.add(runner.files.hash(&path.display().to_string())?);
        }
        if args.iter().any(|a| ["{cxx}", "{clang}", layout::TOOLCHAINS].iter().any(|n| a.contains(n))) {
            key.add(self.toolchain.id);
            self.toolchain.base_flags.iter().for_each(|f| key.add(f));
        }
        for (path, hash) in &inputs {
            key.add(path);
            key.add(hash);
        }
        // A script, for one, may be named only there.
        let mut fetches = Vec::new();
        for name in &runner.ws.fetches {
            // It may read any file of the dependency. One whose name starts the same does no harm.
            if args.iter().any(|a| a.contains(&layout::fetch(name))) {
                key.add(runner.files.hash(&format!("{}/{name}", layout::FETCHED))?);
                fetches.push(name);
            }
        }
        let base = key.finish();
        let mut named = runner.named_files(args.iter().map(|arg| arg.as_str()));
        if let Some(at) = args.iter().position(|arg| arg.contains("{cxx}")) {
            named.extend(runner.hidden_files(self.toolchain, &args[at + 1..])?);
        }
        named.retain(|file| !inputs.iter().any(|(path, _)| path == file));
        let key = runner.with_files(base, &named)?;

        if let Some(e) = runner.failed_commands.lock().unwrap().get(&key) {
            return Err(e.clone());
        }
        let what = format!("command {name}");
        let known = || runner.recorded(key, &what);
        // The key of the result, if the command itself has changed a file that counts.
        let settled = std::cell::Cell::new(key);
        let id = why::Id {
            build: self.resolved.build.clone(),
            kind: "command",
            subject: name.into(),
            target: String::new(),
            more: String::new(),
        };
        let run = || {
            let about = || -> Result<why::Parts> {
                let mut parts = why::Parts::new(&args);
                parts.add("the list of outputs", command.outputs.join(" "));
                parts.add("the toolchain", self.toolchain.id);
                for (tool, path) in &tools {
                    parts.add(format!("tool {tool}"), runner.files.hash(&path.display().to_string())?);
                }
                inputs.iter().for_each(|(path, hash)| parts.file(path, *hash));
                for path in &named {
                    parts.file(path, runner.files.hash(path)?);
                }
                for name in &fetches {
                    parts.add(format!("dependency {name}"), runner.files.hash(&format!("{}/{name}", layout::FETCHED))?);
                }
                Ok(parts)
            };
            runner.begin(&id, &about()?);
            let make = || -> Result<(Generated, u64)> {
                for _ in 0..6 {
                    if let Some(done) = self.generate(name, &args, &tools)? {
                        return Ok(done);
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                fail!("the files it reads keep changing; build again")
            };
            let (mut record, mut peak) = make()?;
            // Whether any of the files that `run` names is another one now.
            let changed = || -> Result<bool> {
                let changed: Vec<&String> = named.iter().filter(|file| !runner.files.unchanged(file)).collect();
                changed.iter().for_each(|file| runner.files.forget(file));
                changed.iter().try_for_each(|file| runner.files.hash(file).map(drop))?;
                Ok(!changed.is_empty())
            };
            let mut key = key;
            if changed()? {
                // Either someone has edited it, or the command changes it itself, and then does so again. The result
                // belongs to what is there afterwards, or it would never be up to date.
                (record, peak) = make()?;
                changed()?;
                key = runner.with_files(base, &named)?;
            }
            runner.check_unchanged(inputs.iter().map(|(path, _)| path))?;
            runner.show(key, &what, &record.said);
            runner.record(key, record.clone())?;
            let mut parts = about()?;
            parts.found(&record.deps, &[]);
            runner.journal.made(key, &parts);
            settled.set(key);
            let context = graph::context(self.toolchain.id, &[]);
            runner.ran.lock().unwrap().push(Ran { kind: "command", subject: name.into(), context });
            Ok((record, peak))
        };
        let record = loop {
            let turn = runner.once(key, &["command", name], LARGE, known, run);
            match turn.inspect_err(|e| _ = runner.failed_commands.lock().unwrap().insert(key, e.clone()))? {
                Turn::Done(record) => break record,
                Turn::Claimed | Turn::Full => std::thread::sleep(AGAIN),
            }
        };
        runner.journal.is(&id, settled.get());
        if runner.options.check_inputs {
            let declared = inputs.iter().map(|(path, _)| path).chain(&named);
            let read = declared.chain(record.deps.iter().map(|(path, _)| path)).cloned().collect();
            self.check_inputs(name, &args, &tools, read, &record.outputs)?;
        }
        let outputs = record.outputs;
        let mut id = Key::new("outputs");
        for (path, blob) in &outputs {
            id.add(path);
            id.add(blob);
        }
        let folder = layout::by_contents(layout::GEN, id.finish());
        for (path, blob) in &outputs {
            runner.place(*blob, &format!("{folder}/{path}"))?;
        }
        Ok(folder)
    }

    /// Runs the command again where there is nothing but the files that it is known to read.
    fn check_inputs(
        &self,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
        read: BTreeSet<String>,
        outputs: &[(String, Hash)],
    ) -> Result<()> {
        let (root, cache) = (&self.runner.ws.root, self.runner.cache);
        // Away from the workspace, so that nothing finds that by looking around.
        let alone = cache.dir.join("tmp").join(cache.scratch_name());
        // What Robin itself puts there is named by its contents, or pinned.
        for folder in [layout::TOOLCHAINS, layout::GEN, layout::FETCH].map(|f| (root.join(f), alone.join(f))) {
            if let Ok(target) = std::fs::canonicalize(&folder.0) {
                toolchain::make_link(&folder.1, &files::plain(target))?;
            }
        }
        for path in read.iter().filter(|p| !layout::is_own(p) && Path::new(p).is_relative()) {
            if path.starts_with("..") {
                fail!("it reads {path}, which is outside the workspace; name it by its full path to check the inputs");
            }
            let to = alone.join(path);
            std::fs::create_dir_all(to.parent().expect("it is in a folder"))
                .and_then(|()| std::fs::copy(root.join(path), &to))
                .map_err(|e| Error(format!("cannot copy {path} to check the inputs: {e}")))?;
        }
        // As deep as in a build.
        let out = format!("{}/{}/{}", layout::TMP, cache.scratch_name(), cache.scratch_name());
        let list = "list what it reads in `inputs`, or in a `depfile`";
        self.start(&alone, &out, name, args, tools)
            .map_err(|e| Error(format!("it fails without the files it does not declare; {list}\n{e}")))?;
        for (output, blob) in outputs {
            let made = std::fs::read(alone.join(&out).join(output)).ok();
            if made.is_none_or(|made| Hash::of_bytes(&made) != *blob) {
                fail!("{output} is not the same without the files it does not declare, or in every run; {list}");
            }
        }
        let _ = std::fs::remove_dir_all(&alone);
        Ok(())
    }

    /// Runs the command in the folder `root`, to put its outputs in `out` there.
    fn start(
        &self,
        root: &Path,
        out: &str,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
    ) -> Result<(Done, String)> {
        std::fs::create_dir_all(root.join(out)).map_err(|e| Error(format!("cannot create {out}: {e}")))?;
        let mut full = Vec::new();
        for arg in args {
            full.push(expand(arg, |n| match n {
                "out" => Some(out.into()),
                "cxx" | "clang" => Some(self.toolchain.cxx.display().to_string()),
                n => tools.get(n).map(|path| path.display().to_string()),
            })?);
        }
        if full.is_empty() {
            fail!("`run` is empty");
        }
        let program = PathBuf::from(full.remove(0));
        let (env, long) = match program == self.toolchain.cxx {
            true => (self.toolchain.env.clone(), Long::File),
            false => (Default::default(), Long::Direct),
        };
        let cmd = Cmd { program, args: full, cwd: root.into(), env, long };
        self.runner.run(&cmd, &format!("command {name}"))
    }

    /// Runs the command. None if a file it read changed at the time.
    fn generate(
        &self,
        name: &str,
        args: &[String],
        tools: &BTreeMap<&str, PathBuf>,
    ) -> Result<Option<(Generated, u64)>> {
        let runner = self.runner;
        let command = &self.resolved.commands[name];
        let root = &runner.ws.root;
        let out = format!("{}/{}", runner.scratch, runner.cache.scratch_name());
        let start = SystemTime::now();
        let (done, said) = self.start(root, &out, name, args, tools)?;

        let mut deps = Vec::new();
        if let Some(depfile) = &command.depfile {
            let text = std::fs::read_to_string(root.join(&out).join(depfile))
                .map_err(|e| Error(format!("it did not write its depfile {depfile}: {e}")))?;
            for path in parse_depfile(&text) {
                let path = files::normal(&within(root, &path));
                if !path.starts_with(&out) {
                    let Some(hash) = runner.files.hash_read(&path, start)? else {
                        runner.check_unchanged([&path].into_iter().filter(|p| runner.files.is_known(p)))?;
                        return Ok(None);
                    };
                    deps.push((path, hash));
                }
            }
        }
        let mut outputs = Vec::new();
        for output in &command.outputs {
            let path = root.join(&out).join(output);
            if !path.is_file() {
                fail!("it did not write its output {output}");
            }
            outputs.push((output.clone(), runner.cache.put_file(&path)?));
        }
        let _ = std::fs::remove_dir_all(root.join(&out));
        Ok(Some((Generated { deps, absent: vec![], outputs, said }, done.peak_bytes)))
    }
}

/// `path` relative to the root if it is an absolute path inside it, so that records hold in every checkout.
pub(super) fn within(root: &Path, path: &str) -> String {
    match Path::new(path).strip_prefix(root) {
        Ok(inside) => inside.display().to_string().replace('\\', "/"),
        Err(_) => path.into(),
    }
}

pub(crate) fn find_tool(tool: &str, names: &[String]) -> Result<PathBuf> {
    if let Some(found) = names.iter().find_map(|name| find_program(name)) {
        return Ok(found);
    }
    fail!("no program for `{{{tool}}}` on PATH (looked for {})", names.join(", "))
}
