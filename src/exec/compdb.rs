//! Writes a compilation database: the command that compiles each source, for editors and other tools. Writes a build
//! database too, if asked to.
use super::archive::member;
use super::build_database::{self, Sets, TranslationUnit, provides};
use super::*;
use crate::compiler::Compile;
use serde_json::Value;

/// Its fields are in the order that those of an old entry are written in.
#[derive(Serialize)]
struct Entry {
    arguments: Vec<String>,
    directory: String,
    file: String,
    output: String,
}

/// An entry of the file: one that was there, whatever it has, or a new one.
#[derive(Serialize)]
#[serde(untagged)]
enum Item {
    Old(Value),
    New(Entry),
}

impl Item {
    fn file(&self) -> Option<&str> {
        match self {
            Item::Old(entry) => entry["file"].as_str(),
            Item::New(entry) => Some(&entry.file),
        }
    }

    fn output(&self) -> Option<&str> {
        match self {
            Item::Old(entry) => entry["output"].as_str(),
            Item::New(entry) => Some(&entry.output),
        }
    }
}

/// An entry, and where it goes.
struct Listed {
    entry: Entry,
    /// Whether it is for a module of the standard library, which nobody names and other entries may need too.
    is_std: bool,
    /// Whether it has the flags that the source's own library gives it.
    is_own: bool,
}

/// Writes the commands for the sources of `request`'s targets to `output`, or replaces only those of `files`. A module
/// that others import with other flags has a command for each. The modules that the commands name are built. If they
/// name none, since editors make them, the modules of the standard library that the sources need have commands too.
/// If `database` is a path, a build database goes there, for the same sources and the modules they need.
/// Returns how many commands it wrote, and lists what went wrong.
pub fn write(
    ws: &Workspace,
    request: &Request,
    files: &[String],
    output: &Path,
    database: Option<&Path>,
    options: &Options,
) -> Result<(usize, Report)> {
    let root = std::path::absolute(&ws.root).map_err(|e| Error(format!("{}: {e}", ws.root.display())))?;
    let named: Vec<PathBuf> = files.iter().map(|file| real(&root.join(file))).collect();
    let others = || if files.is_empty() { Ok(vec![]) } else { others(output, &named) };
    let old_sets = || match database {
        Some(path) if !files.is_empty() => build_database::read(path),
        _ => Ok(vec![]),
    };
    // Before any work, since these may fail.
    others()?;
    old_sets()?;

    let mut request =
        Request { resolved: request.resolved.clone(), targets: request.targets.clone(), products: vec![] };
    query::singly(&mut request.resolved);
    // Its BMI is then the same whichever sources are named.
    request.resolved.std_is_linked = request.resolved.libraries.iter().any(|l| l.kind.is_linked());
    let cache = Cache::open(&options.cache)?;
    let commands = |runner: &Runner| runner.commands(&request, files, &root, database.is_some());
    let ((entries, sets, failures), mut report, _) = session(ws, options, &cache, true, commands)?;
    report.failures = failures;
    let count = entries.len();
    // Others may do this for other files at the same time, and each has to keep what the last one wrote.
    let failed = |e| Error(format!("cannot lock {}: {e}", layout::COMPDB_LOCK));
    let lock = std::fs::File::options().write(true).create(true).truncate(false).open(root.join(layout::COMPDB_LOCK));
    let lock = lock.map_err(failed)?;
    lock.lock().map_err(failed)?;
    let write = |path: &Path, text: &[u8]| {
        // Beside it, since it may be on another disk than the workspace.
        let mut aside = path.as_os_str().to_owned();
        aside.push(format!(".{}", cache.scratch_name()));
        files::write_whole(path, text, Path::new(&aside))
    };
    let commands = || {
        let mut all: Vec<Item> = others()?.into_iter().map(Item::Old).collect();
        for Listed { entry, is_std, is_own } in entries {
            let mut at = all.len();
            if is_std {
                // Those with other flags stay, as other sources need them. The module's own goes before them.
                all.retain(|old| old.output() != Some(&entry.output));
                let first = all.iter().position(|old| is_own && old.file() == Some(&entry.file));
                at = first.unwrap_or(all.len());
            }
            all.insert(at, Item::New(entry));
        }
        write(output, &serde_json::to_vec_pretty(&all).map_err(|e| Error(e.to_string()))?)
    };
    let is_named = |source: &str| named.contains(&real(Path::new(source)));
    // Both at once, since each takes a while for a large workspace.
    let written = std::thread::scope(|scope| {
        let sets =
            database.zip(sets).map(|(path, sets)| scope.spawn(|| write(path, &sets.merged(old_sets()?, is_named)?)));
        commands().and(sets.map_or(Ok(()), |done| done.join().expect("it does not panic")))
    });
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

pub(super) fn real(path: &Path) -> PathBuf {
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
    /// The entries for a compilation database, the sets for a build database if `with_sets`, and what went wrong.
    fn commands(
        &self,
        request: &Request,
        files: &[String],
        root: &Path,
        with_sets: bool,
    ) -> Result<(Vec<Listed>, Option<Sets>, Vec<String>)> {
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
        let reads_bmis = plan.toolchain.compiler.editors_read_bmis();
        let mut needed = vec![false; nodes.len()];
        listed.iter().flat_map(|i| &nodes[*i].deps).for_each(|dep| needed[*dep] = true);
        for i in (0..nodes.len()).rev() {
            if needed[i] {
                nodes[i].deps.iter().for_each(|dep| needed[*dep] = true);
            }
        }
        // The standard library's modules are of no library here.
        let is_std = |node: &Node| !plan.resolved.libraries.iter().any(|l| l.name == node.library);
        if !reads_bmis {
            listed.extend((0..nodes.len()).filter(|i| needed[*i] && is_std(&nodes[*i])));
        }
        let entry_count = listed.len();
        if with_sets {
            // It has all that the sources need, so that each import is of something in it, and says where the BMI of
            // each module is, also of one that nothing imports.
            let known = |i: &usize| !nodes[*i].flags.iter().chain([&nodes[*i].subject]).any(is_unknown);
            let is_listed: HashSet<usize> = listed.iter().copied().collect();
            listed.extend((0..nodes.len()).filter(|i| needed[*i] && !is_listed.contains(i)).filter(known));
            for i in &listed {
                needed[*i] |= provides(&request.resolved, &nodes[*i]).is_some();
            }
        }
        for i in 0..nodes.len() {
            needed[i] &= reads_bmis && !nodes[i].broken && nodes[i].deps.iter().all(|dep| needed[*dep]);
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

        // Without a program nothing compiles `std` for itself, but an importer may have the same flags, as far as they
        // matter to it. It then gets all of the build's, so that its command does not depend on what else is listed.
        let std_flags = flags::context_flags(&plan.resolved.std_flags);
        let std_context = graph::context(plan.toolchain.id, &std_flags);
        let placed: Mutex<HashSet<Hash>> = Mutex::default();
        let place = |bmi: Hash| {
            let is_first = placed.lock().unwrap().insert(bmi);
            if is_first { self.place(bmi, &plan.toolchain.compiler.bmi(bmi)) } else { Ok(()) }
        };
        let folders: Mutex<HashSet<String>> = Mutex::default();
        let describe = |i: usize| -> Result<(Listed, Option<TranslationUnit>)> {
            let node = &nodes[i];
            let is_std = is_std(node);
            let is_own = node.action != Action::Bmi || is_std && node.context == std_context;
            let (mut context, local) = node.flags.split_at(node.context_len);
            if is_own && node.action == Action::Bmi {
                context = &plan.resolved.std_flags;
            }
            let flags = context.iter().chain(local);
            let args = self.arguments(&plan.toolchain, &plan.common, node.language, &node.subject, flags)?;
            let modules: BTreeMap<String, Hash> = inputs(i).into_iter().flat_map(|made| made.modules).collect();
            modules.values().try_for_each(|bmi| place(*bmi))?;
            let folder = format!("{}/{}/{}", layout::COMPDB, plan.build, node.library);
            let output = match is_own {
                true => format!("{folder}/{}.o", member(&node.subject)),
                false => format!("{folder}/{}.{:.8}.o", member(&node.subject), node.context.to_string()),
            };
            // Whoever runs the command as it is needs the folder.
            if folders.lock().unwrap().insert(folder.clone()) {
                std::fs::create_dir_all(self.ws.root.join(&folder))
                    .map_err(|e| Error(format!("cannot create {folder}: {e}")))?;
            }
            let what = Compile {
                args: &args,
                source: &node.subject,
                language: node.language,
                object: true,
                provides: node.scan.as_ref().and_then(|scan| scan.provides.as_deref()),
                modules: &modules,
            };
            let arguments = plan.toolchain.database_entry(&what, &output);
            let directory = root.display().to_string();
            let file = root.join(&node.subject).display().to_string();
            let mut unit = None;
            if with_sets {
                let compiler = plan.toolchain.compiler;
                let bmi =
                    |module: &str| match made[i].lock().unwrap().as_ref().and_then(|made| made.modules.get(module)) {
                        Some(bmi) => place(*bmi).map(|()| compiler.bmi(*bmi)),
                        // There is none. This is where one could be.
                        None => Ok(format!("{}{}", output.strip_suffix('o').unwrap_or(&output), compiler.bmi_ending())),
                    };
                // All that is neither the set's nor about the source's own place.
                let mut local_arguments = [&flags::split(context).1, local].concat();
                if node.language == Language::Cxx && self.look(&node.subject)?.is_module_unit {
                    local_arguments.extend(plan.common.module_unit.iter().cloned());
                }
                local_arguments.extend(plan.toolchain.database_flags(what.provides));
                let provides = provides(&request.resolved, node).map(|module| Ok((module.to_string(), bmi(module)?)));
                unit = Some(TranslationUnit {
                    source: file.clone(),
                    language: build_database::language(node.language).into(),
                    arguments: arguments.clone(),
                    local_arguments,
                    work_directory: directory.clone(),
                    object: output.clone(),
                    private: build_database::is_private(&request.resolved, node),
                    provides: provides.into_iter().collect::<Result<_>>()?,
                    requires: node.scan.as_ref().map(|scan| scan.requires.clone()).unwrap_or_default(),
                });
            }
            Ok((Listed { entry: Entry { arguments, directory, file, output }, is_std, is_own }, unit))
        };
        // They do not depend on each other. A few are not worth a thread.
        let share = listed.len().div_ceil(self.options.jobs.max(1)).max(100);
        let described = std::thread::scope(|scope| {
            let describe = &describe;
            let parts: Vec<_> = listed
                .chunks(share)
                .map(|part| scope.spawn(move || part.iter().map(|i| describe(*i)).collect::<Vec<_>>()))
                .collect();
            parts.into_iter().flat_map(|part| part.join().expect("it does not panic")).collect::<Result<Vec<_>>>()
        })?;
        let mut sets = with_sets.then(|| Sets::new(&plan, &request.resolved, root));
        let mut entries = Vec::new();
        for (at, (entry, unit)) in described.into_iter().enumerate() {
            if let Some((sets, unit)) = sets.as_mut().zip(unit) {
                sets.add(&nodes[listed[at]], unit);
            }
            if at < entry_count {
                entries.push(entry);
            }
        }
        Ok((entries, sets, self.all_problems(failures)))
    }
}
