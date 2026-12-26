//! Lists of what another linker has to link. docs/link-lists.md describes them.
use super::link::is_whole;
use super::*;

/// Changes only if programs that read the list would have to change.
const VERSION: u32 = 1;

#[derive(Serialize)]
struct List<'a> {
    version: u32,
    name: &'a str,
    build: &'a str,
    platform: &'a str,
    profile: &'a str,
    options: &'a BTreeMap<String, crate::manifest::Value>,
    /// For what needs a program that comes with it.
    compiler: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    archiver: Option<String>,
    archives: Vec<Archive>,
    objects: Vec<Named>,
    files: Vec<Named>,
    link_flags: Vec<String>,
    system_libs: Vec<&'a str>,
}

#[derive(Serialize)]
struct Archive {
    target: String,
    kind: String,
    path: String,
    whole: bool,
    hash: String,
}

#[derive(Serialize)]
struct Named {
    path: String,
    hash: String,
}

impl Runner<'_> {
    /// Writes the list of `node`'s inputs. They are where their contents name the folder, so that whoever has read a
    /// list finds what it tells of, whatever is built or fails meanwhile.
    pub(super) fn link_list(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let name = &node.subject;
        let target = plan.resolved.library(name);
        let (mut archives, mut objects) = (Vec::new(), Vec::new());
        for (input, from) in inputs.iter().zip(&node.deps) {
            let from = &plan.nodes[*from];
            if let Some(blob) = input.archive {
                let library = &from.library;
                let path = kept(blob, &plan.resolved.library(library).output);
                let Some(_claim) = self.keep(blob)? else { return Ok(Turn::Claimed) };
                match from.action {
                    // Those are not in the cache.
                    Action::Cargo => self.copy_local(&layout::link_input(blob, "a"), blob, &path)?,
                    _ => self.place(blob, &path)?,
                }
                layout::used(&self.ws.root.join(&path));
                archives.push(Archive {
                    target: library.clone(),
                    kind: plan.resolved.library(library).kind.to_string(),
                    path,
                    whole: is_whole(plan, target, library),
                    hash: blob.to_string(),
                });
            } else {
                let blob = input.object.expect("a link's inputs are objects and archives");
                let path = kept(blob, &format!("{}.o", files::name(&from.subject)));
                let Some(_claim) = self.keep(blob)? else { return Ok(Turn::Claimed) };
                self.place(blob, &path)?;
                objects.push(Named { path, hash: blob.to_string() });
            }
        }
        let parts: Vec<_> = std::iter::once(target).chain(plan.resolved.linked(name)).collect();
        let link_flags = plan.link_flags(name);
        let mut files = Vec::new();
        let paths = self.files_of_link_flags(plan, &link_flags)?;
        for path in &paths {
            let hash = self.files.hash(path)?.to_string();
            files.push(Named { path: path.clone(), hash });
        }
        let shown = |path: &Path| path.display().to_string().replace('\\', "/");
        let list = List {
            version: VERSION,
            name,
            build: &plan.build,
            platform: &plan.resolved.platform,
            profile: &plan.resolved.profile,
            options: &plan.resolved.options,
            compiler: shown(&plan.toolchain.cxx),
            archiver: plan.toolchain.listed_archiver().as_deref().map(shown),
            archives,
            objects,
            files,
            link_flags,
            system_libs: parts.iter().flat_map(|p| &p.system_libs).map(|l| l.as_str()).collect(),
        };
        let text = serde_json::to_vec(&list).map_err(|e| Error(format!("cannot write the list {name}: {e}")))?;
        let path = self.output(&plan.build, &target.output, name);
        let file = self.ws.root.join(&path);
        let id = self.id(plan, "list", node);
        let mut about = why::Parts::new(&list.link_flags);
        about.add("the list of system libraries", list.system_libs.join(" "));
        about.add("the platform", list.platform);
        about.add("the profile", list.profile);
        about.add("the path of the compiler", &list.compiler);
        about.add("the options", serde_json::json!(list.options));
        self.add_inputs(&mut about, plan, node, inputs);
        for path in &paths {
            about.file(path, self.files.hash(path)?);
        }
        let key = Hash::of(&[b"list", path.as_bytes(), &text]);
        // Whoever reads it goes by its time.
        if !std::fs::read(&file).is_ok_and(|there| there == text) {
            self.begin(&id, &about);
            self.files.forget(&path);
            let aside = self.ws.root.join(&self.scratch).join(self.cache.scratch_name());
            files::write_whole(&file, &text, &aside)?;
            self.journal.made(key, &about);
            self.note("list", node);
        }
        self.journal.is(&id, key);
        Ok(Turn::Done(Made::default()))
    }

    /// Keeps others from removing the folder of `blob` as one that no list names. None if somebody is at it.
    fn keep(&self, blob: Hash) -> Result<Option<Claim>> {
        let folder = self.ws.root.join(layout::by_contents(layout::LINK, blob));
        let claim = self.claims.try_claim(tidy::listed_claim(&folder))?;
        if claim.is_some() {
            tidy::will_list(&folder);
        }
        Ok(claim)
    }

    /// The files that `link_flags` name, without those that only the flags for compiles name.
    fn files_of_link_flags(&self, plan: &Planned, link_flags: &[String]) -> Result<Vec<String>> {
        let toolchain = &plan.toolchain;
        let mut paths = self.named_files(flags::may_read(&toolchain.without_hidden_files(link_flags)));
        if toolchain.names_hidden_files(link_flags) {
            // These can still say where the compiler looks.
            let others = [&toolchain.base_flags[..], &plan.resolved.platform_flags].concat();
            let others = toolchain.without_hidden_files(&others);
            let (root, scratch) = (&self.ws.root, self.ws.root.join(&self.scratch));
            // It reads some that no flag names.
            let unnamed = toolchain.hidden_files(&others, root, &scratch)?;
            for path in self.hidden_files(toolchain, &[&others[..], link_flags].concat())? {
                if !unnamed.contains(&path) && !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        Ok(paths)
    }
}

/// Where a file of a list is.
fn kept(blob: Hash, name: &str) -> String {
    format!("{}/{name}", layout::by_contents(layout::LINK, blob))
}
