//! Puts a library's objects in one file.
use super::*;

impl Runner<'_> {
    pub(super) fn archive(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let mut members: Vec<(String, Hash)> = Vec::new();
        for (dep, input) in node.deps.iter().zip(inputs) {
            let object = input.object.expect("an archive's inputs are objects");
            let source = &plan.nodes[*dep].subject;
            let mut name = format!("{}.o", member(source));
            while members.iter().any(|(n, _)| *n == name) {
                name = format!("_{name}");
            }
            members.push((name, object));
        }
        let name = &node.subject;
        let is_wanted = plan.wanted.contains(name);
        let is_linked = plan.nodes.iter().any(|user| {
            matches!(user.action, Action::Link | Action::List)
                && user.deps.iter().any(|dep| std::ptr::eq(&plan.nodes[*dep], node))
        });
        let id = self.id(plan, "archive", node);
        let mut parts = why::Parts::default();
        parts.add("the toolchain", plan.toolchain.id);
        for (dep, (_, object)) in node.deps.iter().zip(&members) {
            parts.object(&plan.nodes[*dep].subject, object);
        }
        // Whether this run has said that it made the archive.
        let is_told = Cell::new(false);
        let mut made = Made::default();

        if thin::USED && is_linked {
            let key = self.archive_key("thin archive 1", plan, &members);
            let run = || {
                self.begin(&id, &parts);
                let mut names = Vec::new();
                for (name, object) in &members {
                    let path = layout::listed(object, name);
                    self.place_listed(*object, &path)?;
                    names.push(path.strip_prefix(layout::LINK).expect("it is there")[1..].to_string());
                }
                // As deep as where it will be, since it has the paths from there. If this process dies, the folder goes
                // like any that no link list names.
                let (folder, own) = (self.ws.root.join(layout::LINK), self.cache.scratch_name());
                let failed = |e| Error(format!("cannot create a folder in {}: {e}", layout::LINK));
                std::fs::create_dir_all(folder.join(&own)).map_err(failed)?;
                let output = format!("{own}/out.a");
                let cmd = plan.toolchain.archive(&names, &output, true, &folder);
                let done = self.run_archive(node, key, &cmd, &folder.join(&output));
                let _ = std::fs::remove_dir_all(folder.join(&own));
                let done = done?;
                self.journal.made(key, &parts);
                self.note("archive", node);
                is_told.set(true);
                Ok(done)
            };
            match self.once(key, &["archive", name], SMALL, || self.known_archive(key), run)? {
                Turn::Done(archive) => made.archive = Some(archive),
                Turn::Claimed => return Ok(Turn::Claimed),
                Turn::Full => return Ok(Turn::Full),
            }
            self.journal.is(&id, key);
        }

        // Whoever gets one from the folder of outputs may take it elsewhere.
        if is_wanted || made.archive.is_none() {
            let key = self.archive_key("archive 1", plan, &members);
            let is_other = made.archive.is_some();
            let run = || {
                match is_other {
                    true => self.journal.done(&id, "the cache had only what links need of it".into()),
                    false => self.begin(&id, &parts),
                }
                let folder = self.ws.root.join(&self.scratch).join(self.cache.scratch_name());
                for (name, object) in &members {
                    self.copy_out(*object, &folder.join(name))?;
                }
                let names: Vec<String> = members.iter().map(|(name, _)| name.clone()).collect();
                let cmd = plan.toolchain.archive(&names, "out.a", false, &folder);
                let done = self.run_archive(node, key, &cmd, &folder.join("out.a"))?;
                let _ = std::fs::remove_dir_all(&folder);
                self.journal.made(key, &parts);
                if !is_told.get() {
                    self.note("archive", node);
                }
                Ok(done)
            };
            let archive = match self.once(key, &["archive", name], SMALL, || self.known_archive(key), run)? {
                Turn::Done(archive) => archive,
                Turn::Claimed => return Ok(Turn::Claimed),
                Turn::Full => return Ok(Turn::Full),
            };
            // One that is only linked into something wanted stays in the cache.
            if is_wanted {
                let file = &plan.resolved.library(name).output;
                self.place(archive, &self.output(&plan.build, file, name))?;
            }
            if !is_other {
                self.journal.is(&id, key);
                return Ok(Turn::Done(Made { archive: Some(archive), ..Made::default() }));
            }
        }
        made.members = Arc::new(members);
        Ok(Turn::Done(made))
    }

    fn archive_key(&self, kind: &str, plan: &Planned, members: &[(String, Hash)]) -> Hash {
        let mut key = Key::new(kind);
        key.add(plan.toolchain.id);
        for (name, object) in members {
            key.add(name);
            key.add(object);
        }
        key.finish()
    }

    fn known_archive(&self, key: Hash) -> Option<Hash> {
        self.cache.get::<Hash>(Kind::Actions, key).filter(|blob| self.has(*blob))
    }

    /// Makes the archive at `path` with `cmd`, and stores it. Also returns the most memory it took.
    fn run_archive(&self, node: &Node, key: Hash, cmd: &Cmd, path: &Path) -> Result<(Hash, u64)> {
        let what = format!("archive {}", node.subject);
        let (done, said) = self.run(cmd, &what)?;
        self.show(key, &what, &said);
        let archive = self.cache.put_file(path)?;
        self.cache.put(Kind::Actions, key, &archive)?;
        Ok((archive, done.peak_bytes))
    }
}

/// An archive member's name: the source's path, so that files with the same name can be told apart.
pub(super) fn member(source: &str) -> String {
    layout::own_name(source).replace(['/', ':'], "__")
}
