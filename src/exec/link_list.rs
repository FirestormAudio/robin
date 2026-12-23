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
    archives: Vec<Archive>,
    objects: Vec<Object>,
    link_flags: Vec<&'a str>,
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
struct Object {
    path: String,
    hash: String,
}

impl Runner<'_> {
    /// Puts `node`'s inputs in the folder of outputs, and the list of them beside them.
    pub(super) fn link_list(&self, plan: &Planned, node: &Node, inputs: &[Made]) -> Result<Turn<Made>> {
        let name = &node.subject;
        let target = plan.resolved.library(name);
        let (mut archives, mut objects) = (Vec::new(), Vec::new());
        for (input, from) in inputs.iter().zip(&node.deps) {
            let from = &plan.nodes[*from];
            if let Some(blob) = input.archive {
                let library = &from.library;
                let path = self.output(&plan.build, &archive_file(library), library);
                self.place(blob, &path)?;
                archives.push(Archive {
                    target: library.clone(),
                    kind: plan.resolved.library(library).kind.to_string(),
                    path,
                    whole: is_whole(plan, target, library),
                    hash: blob.to_string(),
                });
            } else {
                let blob = input.object.expect("a link's inputs are objects and archives");
                let path = self.output(&plan.build, &format!("{name}.link/{}.o", files::name(&from.subject)), name);
                self.place(blob, &path)?;
                objects.push(Object { path, hash: blob.to_string() });
            }
        }
        let parts: Vec<_> = std::iter::once(target).chain(plan.resolved.linked(name)).collect();
        let own = parts.iter().flat_map(|p| &p.link_flags);
        let list = List {
            version: VERSION,
            name,
            build: &plan.build,
            archives,
            objects,
            link_flags: plan.resolved.link_flags.iter().chain(own).map(|f| f.as_str()).collect(),
            system_libs: parts.iter().flat_map(|p| &p.system_libs).map(|l| l.as_str()).collect(),
        };
        let text = serde_json::to_vec(&list).map_err(|e| Error(format!("cannot write the list {name}: {e}")))?;
        let path = self.output(&plan.build, &list_file(name), name);
        let file = self.ws.root.join(&path);
        // Whoever reads it goes by its time.
        if !std::fs::read(&file).is_ok_and(|there| there == text) {
            self.files.forget(&path);
            let aside = self.ws.root.join(&self.scratch).join(self.cache.scratch_name());
            crate::cache::write_whole(&file, &text, &aside)?;
            self.note("list", node);
        }
        Ok(Turn::Done(Made::default()))
    }
}
