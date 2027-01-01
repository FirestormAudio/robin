//! Products: what commands make from programs and link lists. Robin does not know what such a command reads, so it
//! always runs.
use super::*;
use crate::manifest::{JOBS, OUT, Product};

/// The tools that a product names, by name.
pub(super) type Tools = BTreeMap<String, PathBuf>;

/// Those of every product that is asked for, by build and name, or what is wrong with them.
pub(super) type AllTools = BTreeMap<(String, String), std::result::Result<Tools, String>>;

/// Removes what the products of `requests` left the last time, so that a build that ends early leaves nothing old, and
/// what is in the way of theirs now.
pub(super) fn clear(root: &Path, cache: &Cache, requests: &[Request]) -> Result<()> {
    let is_inside = |file: &str, folder: &str| file.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
    for request in requests.iter().filter(|request| !request.products.is_empty()) {
        let owners: Vec<String> = request.products.iter().map(|name| tidy::of_product(name)).collect();
        let outputs = |name: &String| request.resolved.products[name].outputs.iter().cloned();
        let named = request.products.iter().flat_map(|name| outputs(name).map(|file| (file, tidy::of_product(name))));
        let now: tidy::Placed = named.collect();
        let is_old = |file: &str, owner: &str| {
            owners.iter().any(|one| one == owner)
                || now.keys().any(|new| new == file || is_inside(new, file) || is_inside(file, new))
        };
        tidy::clear(root, cache, &request.resolved.build, now.clone(), is_old)?;
    }
    Ok(())
}

/// Removes what the product `name`, or every product, of `build` left the last time, as far as the record knows.
pub fn clear_recorded(root: &Path, cache: &Cache, build: &str, name: Option<&str>) -> Result<()> {
    let wanted = name.map(tidy::of_product);
    let is_old = |_: &str, owner: &str| wanted.as_ref().map_or(tidy::is_product(owner), |wanted| wanted == owner);
    tidy::clear(root, cache, build, tidy::Placed::new(), is_old)
}

/// Finds what the products of `requests` run, before a build that may take long.
pub(super) fn tools(ws: &Workspace, requests: &[Request]) -> AllTools {
    let find = |product: &Product| -> Result<Tools> {
        let names = product.names();
        let named = names.iter().filter_map(|tool| ws.tools.get_key_value(tool));
        let found =
            named.map(|(tool, spec)| Ok((tool.clone(), find_tool(tool, &spec.find)?))).collect::<Result<_>>()?;
        // One with braces in its name may be made by the build, as may what is in Robin's own folder.
        let first = &product.run[0];
        if crate::resolve::names(first).is_empty() && !ws.root.join(first).starts_with(ws.root.join(".robin")) {
            program(&ws.root, first)?;
        }
        Ok(found)
    };
    let mut all = AllTools::new();
    for request in requests {
        for (name, product) in request.products.iter().map(|name| (name, &request.resolved.products[name])) {
            let found = find(product).map_err(|e| format!("{}: product `{name}`: {e}", product.file));
            all.insert((request.resolved.build.clone(), name.clone()), found);
        }
    }
    all
}

/// The program `name`, as a shell would look for it.
fn program(root: &Path, name: &str) -> Result<PathBuf> {
    if Path::new(name).components().count() == 1 {
        return find_program(name).ok_or_else(|| Error(format!("there is no program `{name}` on PATH")));
    }
    let path = root.join(name);
    // Windows adds an ending itself.
    if !path.is_file() && !cfg!(windows) {
        fail!("there is no program `{name}`");
    }
    Ok(path)
}

/// Sets `name` in `env`. If `any_case`, as on Windows, that is the same name however it is written.
fn set(env: &mut BTreeMap<String, String>, name: &str, value: String, any_case: bool) {
    if any_case {
        env.retain(|other, _| other.to_lowercase() != name.to_lowercase());
    }
    env.insert(name.into(), value);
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
        // A link may lead to another of them, which is about to move.
        for file in product.outputs.iter().filter(|file| out.join(file).is_symlink()) {
            let whole = root.join(&self.scratch).join(self.cache.scratch_name());
            let copied = std::fs::copy(out.join(file), &whole).and_then(|_| files::replace(&whole, &out.join(file)));
            copied.map_err(|e| Error(format!("product `{name}`: cannot read `{file}`: {e}")))?;
        }
        self.place_product(plan, name, &product.outputs, &out)?;
        let _ = std::fs::remove_dir_all(&out);
        if last != Some(done.peak_bytes) {
            let _ = self.cache.put(Kind::Stats, stat, &done.peak_bytes);
        }
        let context = graph::context(plan.toolchain.id, &[]);
        self.ran.lock().unwrap().push(Ran { kind: "product", subject: name.into(), context });
        Ok(Turn::Done(()))
    }

    /// Moves `outputs`, those of the product `name`, from `out` to where they belong: all of them or none.
    fn place_product(&self, plan: &Planned, name: &str, outputs: &[String], out: &Path) -> Result<()> {
        let root = &self.ws.root;
        let owner = tidy::of_product(name);
        let _claim = tidy::placing(root, &self.claims, &plan.build)?;
        // First, so that later runs know of them however this one ends.
        let named = outputs.iter().map(|file| (file.clone(), owner.clone())).collect();
        tidy::record(root, self.cache, &plan.build, named)?;
        for file in outputs {
            let to = self.output(&plan.build, file, &owner);
            self.files.forget(&to);
            if let Err(e) = move_file(&out.join(file), &root.join(&to)) {
                for file in outputs {
                    let _ = std::fs::remove_file(root.join(layout::output(&plan.build, file)));
                }
                fail!("product `{name}`: cannot write {to}: {e}");
            }
        }
        Ok(())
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
        let program = program(root, &args.remove(0))?;
        let mut env = users_environment();
        for (name, text) in &product.env {
            set(&mut env, name, expand(text, value)?, cfg!(windows));
        }
        Ok(Cmd { program, args, cwd: root.clone(), env, long: Long::Direct })
    }
}

/// Moves `from` to `to`, whose folder may not be there yet.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to.parent().expect("it is in a folder"))?;
    files::replace(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_set_once_however_it_is_written() {
        let env = || BTreeMap::from([("Path".to_string(), "old".to_string()), ("Other".into(), "o".into())]);
        let (mut windows, mut unix) = (env(), env());
        set(&mut windows, "PATH", "new".into(), true);
        set(&mut unix, "PATH", "new".into(), false);
        assert_eq!(windows, BTreeMap::from([("PATH".into(), "new".into()), ("Other".into(), "o".into())]));
        assert_eq!(unix.len(), 3);
    }
}
