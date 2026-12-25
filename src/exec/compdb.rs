//! Writes a compilation database: the command that compiles each source, for editors and other tools.
use super::archive::member;
use super::compile::{MODULE, module_file};
use super::*;
use serde_json::Value;

#[derive(Serialize)]
struct Entry {
    directory: String,
    file: String,
    arguments: Vec<String>,
    output: String,
}

/// Writes the commands for the sources of `request`'s targets to `output`, or replaces only those of `files`. A module
/// that others import with other flags has a command for each. The modules that the commands name are built. Returns
/// how many commands it wrote, and lists what went wrong.
pub fn write(
    ws: &Workspace,
    request: &Request,
    files: &[String],
    output: &Path,
    options: &Options,
) -> Result<(usize, Report)> {
    let root = std::path::absolute(&ws.root).map_err(|e| Error(format!("{}: {e}", ws.root.display())))?;
    let named: Vec<PathBuf> = files.iter().map(|file| real(&root.join(file))).collect();
    let others = || if files.is_empty() { Ok(vec![]) } else { others(output, &named) };
    // Before any work, since this may fail.
    others()?;

    let mut request = Request { resolved: request.resolved.clone(), targets: request.targets.clone() };
    query::singly(&mut request.resolved);
    let cache = Cache::open(&options.cache)?;
    let commands = |runner: &Runner| runner.commands(&request, files, &root);
    let ((entries, failures), mut report, _) = session(ws, options, &cache, true, commands)?;
    report.failures = failures;
    let count = entries.len();
    // Others may do this for other files at the same time, and each has to keep what the last one wrote.
    let failed = |e| Error(format!("cannot lock {}: {e}", layout::COMPDB_LOCK));
    let lock = std::fs::File::options().write(true).create(true).truncate(false).open(root.join(layout::COMPDB_LOCK));
    let lock = lock.map_err(failed)?;
    lock.lock().map_err(failed)?;
    let mut all = others()?;
    for entry in entries {
        all.push(serde_json::to_value(entry).map_err(|e| Error(e.to_string()))?);
    }
    let text = serde_json::to_vec_pretty(&all).map_err(|e| Error(e.to_string()))?;
    // Beside it, since it may be on another disk than the workspace.
    let mut aside = output.as_os_str().to_owned();
    aside.push(format!(".{}", cache.scratch_name()));
    let written = files::write_whole(output, &text, Path::new(&aside));
    // By hand, since a process forked at this moment would hold a copy of the lock a little longer.
    let _ = lock.unlock();
    written?;
    Ok((count, report))
}

/// The entries at `path` for files other than `named`. None, if there is no such file.
fn others(path: &Path, named: &[PathBuf]) -> Result<Vec<Value>> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        read => read.map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?,
    };
    let Ok(mut entries) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
        fail!("{} is no list of compile commands; remove it, or choose another file with --output", path.display());
    };
    entries.retain(|entry| {
        let part = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        !named.contains(&real(&Path::new(part("directory")).join(part("file"))))
    });
    Ok(entries)
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or(path.into())
}

/// The path from the workspace of a source given by an absolute path or by that.
pub fn source(root: &Path, file: &str) -> Result<String> {
    if !Path::new(file).is_absolute() {
        return Ok(files::normal(&file.replace('\\', "/")));
    }
    match real(Path::new(file)).strip_prefix(real(root)) {
        Ok(inside) => Ok(inside.display().to_string().replace('\\', "/")),
        Err(_) => fail!("{file} is not in the workspace"),
    }
}

impl Runner<'_> {
    fn commands(&self, request: &Request, files: &[String], root: &Path) -> Result<(Vec<Entry>, Vec<String>)> {
        self.forget_problems();
        let plan = self.plan(request)?;
        let nodes = &plan.nodes;
        let libraries: HashSet<&str> = request.targets.iter().map(String::as_str).collect();
        // Without the outputs of a command that failed, there is no telling.
        let is_unknown = |text: &String| plan.resolved.commands.keys().any(|c| text.contains(&format!("{{{c}}}")));
        let is_listed = |node: &Node| {
            matches!(node.action, Action::Compile { .. } | Action::Bmi)
                && !(node.broken && node.flags.iter().chain([&node.subject]).any(is_unknown))
                && libraries.contains(node.library.as_str())
                && (files.is_empty() || files.contains(&node.subject))
        };
        // A module has an entry for each set of flags that it is built with, so that a tool which builds modules itself
        // finds one that its importer can read. Its own comes first, since clangd takes no other.
        let mut listed: Vec<usize> = (0..nodes.len()).filter(|i| is_listed(&nodes[*i])).collect();
        listed.sort_by_key(|i| nodes[*i].action == Action::Bmi);

        // The modules they import, directly or not. Each node comes after those it depends on.
        let mut needed = vec![false; nodes.len()];
        listed.iter().flat_map(|i| &nodes[*i].deps).for_each(|dep| needed[*dep] = true);
        for i in (0..nodes.len()).rev() {
            if needed[i] {
                nodes[i].deps.iter().for_each(|dep| needed[*dep] = true);
            }
        }
        for i in 0..nodes.len() {
            needed[i] &= !nodes[i].broken && nodes[i].deps.iter().all(|dep| needed[*dep]);
        }
        let made: Vec<Mutex<Option<Made>>> = nodes.iter().map(|_| Mutex::default()).collect();
        let inputs = |i: usize| -> Vec<Made> {
            nodes[i].deps.iter().filter_map(|dep| made[*dep].lock().unwrap().clone()).collect()
        };
        let deps: Vec<Vec<usize>> =
            nodes.iter().enumerate().map(|(i, n)| if needed[i] { n.deps.clone() } else { vec![] }).collect();
        let failures = schedule(&deps, self.options.jobs, true, |i| {
            if !needed[i] {
                return Ok(Turn::Done(()));
            }
            Ok(match self.compile(&plan, &nodes[i], &inputs(i))? {
                Turn::Done(result) => {
                    *made[i].lock().unwrap() = Some(result);
                    Turn::Done(())
                }
                Turn::Claimed => Turn::Claimed,
                Turn::Full => Turn::Full,
            })
        });

        let mut placed: HashSet<Hash> = HashSet::new();
        let mut entries = Vec::new();
        for i in listed {
            let node = &nodes[i];
            let mut arguments = vec![plan.toolchain.cxx.display().to_string()];
            arguments.extend(self.arguments(
                &plan.toolchain,
                &plan.common,
                node.language,
                &node.subject,
                node.flags.iter(),
            )?);
            let modules: BTreeMap<String, Hash> = inputs(i).into_iter().flat_map(|made| made.modules).collect();
            for (name, bmi) in modules {
                if placed.insert(bmi) {
                    self.place(bmi, &layout::bmi(bmi))?;
                }
                arguments.push(module_file(&name, bmi));
            }
            if node.scan.as_ref().is_some_and(|scan| scan.provides.is_some()) {
                arguments.extend(MODULE.map(String::from));
            }
            let folder = format!("{}/{}/{}", layout::COMPDB, plan.build, node.library);
            let output = match node.action {
                Action::Bmi => format!("{folder}/{}.{:.8}.o", member(&node.subject), node.context.to_string()),
                _ => format!("{folder}/{}.o", member(&node.subject)),
            };
            // Whoever runs the command as it is needs the folder.
            std::fs::create_dir_all(self.ws.root.join(&folder))
                .map_err(|e| Error(format!("cannot create {folder}: {e}")))?;
            arguments.extend(["-c", &node.subject, "-o", &output].map(String::from));
            entries.push(Entry {
                directory: root.display().to_string(),
                file: root.join(&node.subject).display().to_string(),
                arguments,
                output,
            });
        }
        Ok((entries, self.all_problems(failures)))
    }
}
