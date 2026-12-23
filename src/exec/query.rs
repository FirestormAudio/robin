//! Describes a build to other programs. `docs/query.md` has the format.
use super::*;
use crate::manifest::Test;

/// Changes when a program that reads the document would have to.
const VERSION: u32 = 1;

#[derive(Serialize)]
pub struct Document {
    version: u32,
    build: String,
    options: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    emulator: Vec<String>,
    targets: BTreeMap<String, Target>,
    tests: BTreeMap<String, TestInfo>,
}

#[derive(Serialize)]
struct Target {
    kind: String,
    folder: String,
    deps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    variant_of: Option<String>,
    /// For an executable, all the libraries in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<Vec<String>>,
    outputs: Vec<String>,
    sources: Vec<Source>,
}

#[derive(Serialize)]
struct Source {
    path: String,
    language: &'static str,
    flags: Vec<String>,
    reads: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provides: Option<String>,
    /// The modules it imports, each with its source.
    imports: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct TestInfo {
    run: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    labels: Vec<String>,
    timeout: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    folder: String,
}

/// Describes the targets of `request` and all those they depend on, and with `all_tests` also the tests that run
/// something else. Only commands that make sources or flags run.
pub fn query(ws: &Workspace, request: &Request, all_tests: bool, options: &Options) -> Result<(Document, Report)> {
    let mut request = Request { resolved: request.resolved.clone(), targets: request.targets.clone() };
    if !request.targets.is_empty() {
        request.targets = graph::reachable(&request.resolved, &request.targets).into_iter().map(String::from).collect();
    }
    singly(&mut request.resolved);
    let cache = Cache::open(&options.cache)?;
    let (document, report, _) = session(ws, options, &cache, false, |runner| runner.describe(&request, all_tests))?;
    Ok((document, report))
}

/// Leaves out what only a build needs: each source is taken by itself, and nothing is linked.
pub(super) fn singly(resolved: &mut Resolved) {
    for library in &mut resolved.libraries {
        library.unity = None;
        library.link_flags.clear();
    }
}

impl Runner<'_> {
    fn describe(&self, request: &Request, all_tests: bool) -> Result<Document> {
        let plan = self.plan(request)?;
        let resolved = &plan.resolved;
        let is_wanted = |name: &str| request.targets.is_empty() || request.targets.iter().any(|t| t == name);
        let mut targets = BTreeMap::new();
        for library in resolved.libraries.iter().filter(|l| is_wanted(&l.name)) {
            let is_program = library.kind.is_linked();
            let linked = || resolved.linked(&library.name).into_iter().map(|l| l.name.clone()).collect();
            let target = Target {
                kind: library.kind.to_string(),
                folder: folder(&library.file),
                deps: library.deps.clone(),
                variant_of: library.variant_of.clone(),
                links: is_program.then(linked),
                outputs: vec![],
                sources: vec![],
            };
            targets.insert(library.name.clone(), target);
        }
        let provides = |node: &'_ Node| Some((node.scan.as_ref()?.provides.clone()?, node.subject.clone()));
        let modules: HashMap<String, String> = plan.nodes.iter().filter_map(provides).collect();
        for node in &plan.nodes {
            // The modules of `std` are nobody's here.
            let Some(target) = targets.get_mut(&node.library) else { continue };
            match node.action {
                Action::Bmi => {}
                Action::Compile { .. } => target.sources.push(self.source(&plan, node, &modules)?),
                Action::Archive | Action::Cargo => {
                    target.outputs.push(output_path(&plan.build, &archive_file(&node.subject)));
                }
                Action::Link => {
                    target.outputs.push(output_path(&plan.build, &resolved.library(&node.subject).output));
                }
                Action::List => target.outputs.push(output_path(&plan.build, &list_file(&node.subject))),
            }
        }
        targets.values_mut().for_each(|t| t.sources.sort_by(|a, b| a.path.cmp(&b.path)));
        let runs = |test: &Test| all_tests || is_wanted(&test.run);
        let tests = resolved.tests.iter().filter(|(_, test)| runs(test));
        let tests = tests.map(|(name, test)| (name.clone(), about(test, &plan.build))).collect();
        let (options, emulator) = (resolved.options.clone(), resolved.emulator.clone());
        Ok(Document { version: VERSION, build: plan.build.clone(), options, emulator, targets, tests })
    }

    fn source(&self, plan: &Planned, node: &Node, modules: &HashMap<String, String>) -> Result<Source> {
        let scan = node.scan.as_ref().expect("every source is scanned");
        let imports = scan.requires.iter().filter_map(|m| Some((m.clone(), modules.get(m)?.clone())));
        Ok(Source {
            path: node.subject.clone(),
            language: match node.language {
                Language::Cxx => "c++",
                Language::C => "c",
                Language::Asm | Language::PreprocessedAsm => "assembly",
            },
            flags: self.arguments(&plan.common, node.language, &node.subject, node.flags.iter())?,
            reads: scan.deps.iter().map(|(path, _)| files::normal(path)).collect(),
            provides: scan.provides.clone(),
            imports: imports.collect(),
        })
    }
}

fn about(test: &Test, build: &str) -> TestInfo {
    TestInfo {
        run: test.run.clone(),
        args: test.args.clone(),
        env: test.env.clone().into_iter().collect(),
        labels: test.labels.clone(),
        timeout: test.timeout,
        output: test.output.as_ref().map(|file| output_path(build, file)),
        folder: folder(&test.file),
    }
}

/// The folder of a robin.toml.
fn folder(file: &str) -> String {
    file.rsplit_once('/').map_or(".", |(folder, _)| folder).into()
}
