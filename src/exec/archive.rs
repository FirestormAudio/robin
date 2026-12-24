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
        let mut key = Key::new("archive 1");
        key.add(plan.toolchain.id);
        for (name, object) in &members {
            key.add(name);
            key.add(object);
        }
        let key = key.finish();
        let known = || self.cache.get::<Hash>(Kind::Actions, key).filter(|blob| self.has(*blob));
        let id = self.id(plan, "archive", node);
        let run = || {
            let mut parts = why::Parts::default();
            parts.add("the toolchain", plan.toolchain.id);
            for (dep, (_, object)) in node.deps.iter().zip(&members) {
                parts.object(&plan.nodes[*dep].subject, object);
            }
            self.begin(&id, &parts);
            let folder = format!("{}/{}", self.scratch, self.cache.scratch_name());
            for (name, object) in &members {
                self.copy_out(*object, &self.ws.root.join(&folder).join(name))?;
            }
            // `q` adds without looking for members to replace, and `D` leaves out times and owners.
            let mut args = vec!["qcsD".to_string(), "out.a".into()];
            args.extend(members.iter().map(|(name, _)| name.clone()));
            let program = plan.toolchain.ar.clone();
            // On Windows, it would otherwise read the file by the rules there.
            let long = Long::FileAfter("--rsp-quoting=posix");
            let cmd = Cmd { program, args, cwd: self.ws.root.join(&folder), env: Default::default(), long };
            let what = format!("archive {}", node.subject);
            let (done, said) = self.run(&cmd, &what)?;
            self.show(key, &what, &said);
            let archive = self.cache.put_file(&self.ws.root.join(&folder).join("out.a"))?;
            let _ = std::fs::remove_dir_all(self.ws.root.join(&folder));
            self.cache.put(Kind::Actions, key, &archive)?;
            self.journal.made(key, &parts);
            self.note("archive", node);
            Ok((archive, done.peak_bytes))
        };
        let archive = match self.once(key, &["archive", &node.subject], SMALL, known, run)? {
            Turn::Done(archive) => archive,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        self.journal.is(&id, key);
        // One that is only linked into something wanted stays in the cache.
        if plan.wanted.is_empty() || plan.wanted.contains(&node.subject) {
            let name = &node.subject;
            let file = &plan.resolved.library(name).output;
            self.place(archive, &self.output(&plan.build, file, name))?;
        }
        Ok(Turn::Done(Made { archive: Some(archive), ..Made::default() }))
    }
}

/// An archive member's name: the source's path, so that files with the same name can be told apart.
pub(super) fn member(source: &str) -> String {
    layout::own_name(source).replace(['/', ':'], "__")
}
