//! Links executables.
use super::*;

/// How often to link again because a file the linker read was being written.
const TRIES: usize = 5;

impl Runner<'_> {
    /// Links `node`'s inputs, in their order, into an executable.
    pub(super) fn link(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let name = &node.subject;
        let (linker, linker_id) = plan.linker.as_ref().expect("found if anything is linked");
        // Named by their contents, so that no other build changes them, and the same in every checkout.
        let mut files = Vec::new();
        for input in inputs {
            let (blob, ending) = match (input.archive, input.object) {
                (Some(archive), _) => (archive, "a"),
                (None, object) => (object.expect("a link's inputs are objects and archives"), "o"),
            };
            files.push((blob, format!(".robin/link/{blob}.{ending}")));
        }
        let program = plan.resolved.library(name);
        let parts: Vec<_> = std::iter::once(program).chain(plan.resolved.linked(name)).collect();

        let mut args = plan.toolchain.base_flags.clone();
        args.extend(plan.resolved.platform_flags.iter().cloned());
        // Those are for compiling, and a link has no use for many of them.
        args.extend(["-Wno-unused-command-line-argument".to_string(), format!("--ld-path={linker}")]);
        args.extend(plan.resolved.link_flags.iter().cloned());
        args.extend(parts.iter().flat_map(|p| &p.link_flags).cloned());
        let flags = args.clone();
        args.extend(files.iter().map(|(_, path)| path.clone()));
        args.extend(parts.iter().flat_map(|p| &p.system_libs).map(|l| format!("-l{l}")));

        let mut key = Key::new("link 1");
        key.add(plan.toolchain.id);
        key.add(linker_id);
        key.add(name);
        args.iter().for_each(|a| key.add(a));
        let key = self.with_flag_files(key.finish(), &flags)?;
        let what = format!("link {name}");
        let known = || self.recorded(key, &what);
        let run = || {
            for (blob, path) in &files {
                self.place(*blob, path)?;
            }
            let mut tries = 0;
            let (made, peak) = loop {
                match self.run_link(plan, name, &args)? {
                    Some(done) => break done,
                    None if tries == TRIES => fail!("{what}: the files it reads keep changing; build again"),
                    None => tries += 1,
                }
                std::thread::sleep(Duration::from_millis(30));
            };
            self.check_unchanged(self.flag_files(&flags).iter())?;
            self.show(key, &what, &made.said);
            self.record(key, made.clone())?;
            self.note("link", node);
            Ok((made, peak))
        };
        let made = match self.once(key, &["link", name], LARGE, known, run)? {
            Turn::Done(made) => made,
            Turn::Claimed => return Ok(Turn::Claimed),
            Turn::Full => return Ok(Turn::Full),
        };
        self.place_program(made.outputs[0].1, &format!(".robin/out/{}/{name}", plan.build))?;
        Ok(Turn::Done(Made::default()))
    }

    /// None if a file it read changed at the time.
    fn run_link(&self, plan: &Planned, name: &str, args: &[String]) -> Result<Option<(Generated, u64)>> {
        let root = &self.ws.root;
        let aside = format!("{}/{}", self.scratch, self.cache.scratch_name());
        let (out, list) = (format!("{aside}.out"), format!("{aside}.d"));
        let mut args = args.to_vec();
        if cfg!(target_os = "macos") {
            // The debug information names the objects, which should not depend on the checkout.
            args.extend([format!("-Wl,-dependency_info,{list}"), "-Wl,-oso_prefix,.".into()]);
        } else {
            args.push(format!("-Wl,--dependency-file={list}"));
        }
        args.extend(["-o".to_string(), out.clone()]);
        let start = SystemTime::now();
        let cmd = Cmd { program: plan.toolchain.clang.clone(), args, cwd: root.clone(), env: Default::default() };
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
            if path.starts_with(".robin/link/") || path.starts_with(".robin/tmp/") || !root.join(&path).is_file() {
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
        Ok(Some((Generated { deps, outputs, said }, done.peak_bytes)))
    }

    fn place_program(&self, blob: Hash, path: &str) -> Result<()> {
        self.place(blob, path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = self.ws.root.join(path);
            let failed = |e| Error(format!("cannot make {path} executable: {e}"));
            let mut mode = std::fs::metadata(&file).map_err(failed)?.permissions();
            if mode.mode() & 0o111 == 0 {
                mode.set_mode(mode.mode() | 0o755);
                std::fs::set_permissions(&file, mode).map_err(failed)?;
            }
        }
        Ok(())
    }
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
