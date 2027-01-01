//! Products: what commands make from programs and link lists. Robin does not know what such a command reads, so it always
//! runs.
use super::*;
use crate::manifest::{JOBS, OUT, Product};

/// The tools that products name, by name.
pub(super) type Tools = BTreeMap<String, PathBuf>;

/// Removes what the products of `requests` left the last time, so that a build that ends early leaves nothing old.
pub(super) fn clear(root: &Path, requests: &[Request]) -> Result<()> {
    for request in requests {
        for file in request.products.iter().flat_map(|name| &request.resolved.products[name].outputs) {
            let path = layout::output(&request.resolved.build, file);
            match std::fs::remove_file(root.join(&path)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => fail!("cannot remove {path}: {e}"),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Finds the tools that the products of `requests` name.
pub(super) fn tools(ws: &Workspace, requests: &[Request]) -> Result<Tools> {
    let mut found = Tools::new();
    for request in requests {
        for (name, product) in request.products.iter().map(|name| (name, &request.resolved.products[name])) {
            for (tool, spec) in product.names().iter().filter_map(|tool| ws.tools.get_key_value(tool)) {
                let path = find_tool(tool, &spec.find);
                let path = path.map_err(|e| Error(format!("{}: product `{name}`: {e}", product.file)))?;
                found.insert(tool.clone(), path);
            }
        }
    }
    Ok(found)
}

impl Runner<'_> {
    /// Makes the product `name` of `plan`, whose programs and link lists are there.
    pub(super) fn product(&self, plan: &Planned, name: &str, tools: &Tools) -> Result<Turn<()>> {
        let product = &plan.resolved.products[name];
        let what = format!("product {name}");
        // Another Robin may be making it from other options.
        let folder = self.ws.root.join(layout::OUT).join(&plan.build);
        let claim = Hash::of(&[b"product", folder.display().to_string().as_bytes(), name.as_bytes()]);
        let Some(_claim) = self.claims.try_claim(claim)? else { return Ok(Turn::Claimed) };
        let stat = Hash::of(&[b"product", plan.build.as_bytes(), name.as_bytes()]);
        let last = self.cache.get::<u64>(Kind::Stats, stat);
        let Some(_slot) = self.budget.try_take(last.map_or(LARGE, |peak| peak + peak / 10))? else {
            return Ok(Turn::Full);
        };
        let _doing = progress::doing(what.clone());
        let more = self.spare_cores()?;

        let root = &self.ws.root;
        let out = root.join(&self.scratch).join(self.cache.scratch_name());
        std::fs::create_dir(&out).map_err(|e| Error(format!("cannot create {}: {e}", out.display())))?;
        let jobs = (more.len() + 1).to_string();
        let cmd = self.product_command(plan, product, tools, &out.display().to_string(), &jobs)?;
        self.check_lists(plan, name)?;
        let done = self.run(&cmd, &what);
        // If it failed, that may be why.
        self.check_lists(plan, name)?;
        let (done, said) = done?;
        let said = format!("{}{said}", String::from_utf8_lossy(&done.stdout)).trim_end().to_string();
        self.show(Hash::of(&[what.as_bytes(), plan.build.as_bytes(), said.as_bytes()]), &what, &said);

        if let Some(file) = product.outputs.iter().find(|file| !out.join(file).is_file()) {
            fail!("product `{name}` did not write `{file}` in `{{out}}`");
        }
        let placed = product.outputs.iter().try_for_each(|file| {
            let to = self.output(&plan.build, file, &tidy::of_product(name));
            self.files.forget(&to);
            let moved = move_file(&out.join(file), &root.join(&to));
            moved.map_err(|e| Error(format!("product `{name}`: cannot write {to}: {e}")))
        });
        if placed.is_err() {
            // All of them or none.
            for file in &product.outputs {
                let _ = std::fs::remove_file(root.join(layout::output(&plan.build, file)));
            }
        }
        placed?;
        let _ = std::fs::remove_dir_all(&out);
        if last != Some(done.peak_bytes) {
            let _ = self.cache.put(Kind::Stats, stat, &done.peak_bytes);
        }
        let context = graph::context(plan.toolchain.id, &[]);
        self.ran.lock().unwrap().push(Ran { kind: "product", subject: name.into(), context });
        Ok(Turn::Done(()))
    }

    /// Fails if a link list that the product `name` gets is no longer as this run made it.
    fn check_lists(&self, plan: &Planned, name: &str) -> Result<()> {
        let lists = self.lists.lock().unwrap();
        for need in plan.resolved.products[name].names() {
            let Some(made) = lists.get(&(plan.build.clone(), need.clone())) else { continue };
            let path = layout::output(&plan.build, &plan.resolved.library(&need).output);
            if !std::fs::read(self.ws.root.join(path)).is_ok_and(|now| Hash::of_bytes(&now) == *made) {
                fail!("product `{name}`: another build changed `{need}` meanwhile; build again");
            }
        }
        Ok(())
    }

    /// The command of `product`, with all its braces filled in.
    fn product_command(&self, plan: &Planned, product: &Product, tools: &Tools, out: &str, jobs: &str) -> Result<Cmd> {
        let root = &self.ws.root;
        let programs = self.programs.lock().unwrap();
        let value = |name: &str| -> Option<String> {
            if name == OUT {
                return Some(out.into());
            }
            if name == JOBS {
                return Some(jobs.into());
            }
            if let Some(tool) = tools.get(name) {
                return Some(tool.display().to_string());
            }
            let library = plan.resolved.libraries.iter().find(|l| l.name == name)?;
            let path = match library.kind {
                crate::manifest::Kind::LinkList => layout::output(&plan.build, &library.output),
                _ => programs.get(&(plan.build.clone(), name.into()))?.clone(),
            };
            Some(root.join(path).display().to_string())
        };
        let mut args = product.run.iter().map(|arg| expand(arg, value)).collect::<Result<Vec<_>>>()?;
        let program = args.remove(0);
        // As a shell would look for it.
        let found = if Path::new(&program).components().count() > 1 {
            Some(root.join(&program))
        } else {
            find_program(&program)
        };
        let Some(program) = found else { fail!("{}: there is no program `{program}` on PATH", product.file) };
        let mut env = users_environment();
        for (name, text) in &product.env {
            env.insert(name.clone(), expand(text, value)?);
        }
        Ok(Cmd { program, args, cwd: root.clone(), env, long: Long::Direct })
    }
}

/// Moves `from` to `to`, whose folder may not be there yet.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to.parent().expect("it is in a folder"))?;
    if from.is_symlink() {
        // It may lead to another file in the folder that goes.
        let whole = from.with_added_extension("whole");
        std::fs::copy(from, &whole)?;
        return files::replace(&whole, to);
    }
    files::replace(from, to)
}
