//! Static libraries that Cargo builds. Cargo itself knows whether there is anything to do, so it always runs.
use super::commands::within;
use super::*;

impl Runner<'_> {
    pub(super) fn cargo(&self, plan: &Planned, node: &Node) -> Result<Turn<Made>> {
        let name = &node.subject;
        let cargo = plan.resolved.library(name).cargo.as_ref().expect("the graph has Cargo's targets only");
        // Each set of features has a folder of its own, so that builds do not undo each other's work.
        let mut variant = Key::new("cargo 1");
        cargo.features.iter().chain(&cargo.target).for_each(|part| variant.add(part));
        let folder = format!("{}/{name}-{}", layout::CARGO, &variant.finish().to_string()[..8]);
        let root = &self.ws.root;
        let command = |args| -> Result<Cmd> {
            // Cargo and rustup need the user's own settings.
            let own = |(name, value): (std::ffi::OsString, std::ffi::OsString)| {
                Some((name.into_string().ok()?, value.into_string().ok()?))
            };
            Ok(Cmd {
                program: find_tool("cargo", &["cargo".into()])?,
                args,
                cwd: root.join(&cargo.dir),
                env: std::env::vars_os().filter_map(own).collect(),
                long: Long::Direct,
            })
        };
        // What its largest process took when it last had work to do.
        let stat = Hash::of(&[b"cargo", folder.as_bytes()]);
        let last = self.cache.get::<u64>(Kind::Stats, stat);
        // Nobody else may replace the library before it is copied.
        let whole = root.join(&folder).display().to_string();
        let Some(_claim) = self.claims.try_claim(tidy::cargo_claim(&root.join(&folder)))? else {
            return Ok(Turn::Claimed);
        };
        // rustup installs the toolchain that a folder names when it is first used there, and fails if that happens twice
        // at once.
        if last.is_none() && !self.cargo_ready.lock().unwrap().contains(&cargo.dir) {
            let Some(_setup) = self.claims.try_claim(Hash::of(&[b"cargo toolchain"]))? else {
                return Ok(Turn::Claimed);
            };
            // If it fails, so does the build below, which says why.
            let _ = crate::process::run(&command(vec!["--version".into()])?, &root.join(&self.scratch));
            self.cargo_ready.lock().unwrap().insert(cargo.dir.clone());
        }
        let Some(_slot) = self.budget.try_take(last.map_or(LARGE, |peak| peak + peak / 10))? else {
            return Ok(Turn::Full);
        };
        let used = root.join(&folder).join(tidy::CARGO_USED);
        if used.is_file() {
            layout::used(&used);
        } else {
            // Without it, the folder goes sooner.
            let _ = std::fs::create_dir_all(root.join(&folder)).and_then(|()| std::fs::write(&used, ""));
        }
        let _doing = crate::progress::doing(format!("cargo {name}"));
        // More cores if there are any to spare, but no more than half of them.
        let mut more = Vec::new();
        while more.len() + 1 < self.budget.cores() / 2 {
            let Some(slot) = self.budget.try_take(SMALL)? else { break };
            more.push(slot);
        }

        let jobs = (more.len() + 1).to_string();
        let mut args = vec!["build", "--quiet", "--color", "never", "--message-format", "json-render-diagnostics"];
        args.extend(["--lib", "--package", &cargo.package, "--profile", &cargo.profile]);
        args.extend(["--jobs", &jobs, "--target-dir", &whole]);
        for feature in &cargo.features {
            args.extend(["--features", feature]);
        }
        if let Some(target) = &cargo.target {
            args.extend(["--target", target]);
        }
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        let cmd = command(args)?;
        let line = format!("{} {}", cmd.program.display(), cmd.args.join(" "));
        if self.options.verbose {
            crate::progress::say(&line);
        }
        let done = crate::process::run(&cmd, &root.join(&self.scratch))?;
        let said = String::from_utf8_lossy(&done.stderr).trim_end().to_string();
        let what = format!("cargo {name}");
        if !done.ok {
            fail!("{what} failed ({}):\n{line}\n{said}", done.status);
        }
        self.show(Hash::of(&[what.as_bytes(), said.as_bytes()]), &what, &said);

        let Messages { library, worked } = read_messages(&String::from_utf8_lossy(&done.stdout));
        let Some(library) = library else {
            fail!(
                "{what}: package `{}` makes no static library; its Cargo.toml needs, under [lib]: \
                 crate-type = [\"staticlib\"]",
                cargo.package
            );
        };
        if worked {
            self.note("cargo", node);
            self.journal.done(&self.id(plan, "cargo", node), "Cargo had something to do".into());
            if last != Some(done.peak_bytes) {
                let _ = self.cache.put(Kind::Stats, stat, &done.peak_bytes);
            }
        }
        // It may hold the paths of this checkout, so it is not kept in the cache, only beside the other link inputs.
        let made = files::normal(&within(root, &library));
        let hash = self.files.hash(&made)?;
        let input = layout::link_input(hash, "a");
        self.copy_local(&made, hash, &input)?;
        layout::used(&root.join(&input));
        if plan.wanted.is_empty() || plan.wanted.contains(name) {
            let file = &plan.resolved.library(name).output;
            self.copy_local(&made, hash, &self.output(&plan.build, file, name))?;
        }
        Ok(Turn::Done(Made { archive: Some(hash), ..Made::default() }))
    }

    /// Makes `to` a copy of `from`, whose contents are `hash`, unless it is one.
    pub(super) fn copy_local(&self, from: &str, hash: Hash, to: &str) -> Result<()> {
        if self.files.hash(to).is_ok_and(|there| there == hash) {
            return Ok(());
        }
        let root = &self.ws.root;
        let failed = |e| Error(format!("cannot copy {from} to {to}: {e}"));
        let aside = root.join(&self.scratch).join(self.cache.scratch_name());
        std::fs::copy(root.join(from), &aside).map_err(failed)?;
        let target = root.join(to);
        std::fs::create_dir_all(target.parent().expect("it is in a folder")).map_err(failed)?;
        self.files.forget(to);
        let done = files::replace(&aside, &target).map_err(failed);
        // On Windows, another build that has just put it there may have it open.
        if done.is_err() && self.files.hash(to).is_ok_and(|there| there == hash) { Ok(()) } else { done }
    }
}

struct Messages {
    /// The last static library made, which is the package's own.
    library: Option<String>,
    /// Whether Cargo compiled anything.
    worked: bool,
}

fn read_messages(text: &str) -> Messages {
    let mut found = Messages { library: None, worked: false };
    for message in text.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()) {
        if message["reason"] != "compiler-artifact" {
            continue;
        }
        found.worked |= message["fresh"] == false;
        let is_static =
            message["target"]["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|k| k == "staticlib"));
        let files = message["filenames"].as_array().into_iter().flatten().filter_map(|f| f.as_str());
        if let Some(file) = files.filter(|_| is_static).find(|f| f.ends_with(".a") || f.ends_with(".lib")) {
            found.library = Some(file.to_string());
        }
    }
    found
}
