//! Looks for mistakes in builds: scans their sources and plans what there is to do, and then does none of it.
use super::*;
use crate::graph::Missing;
use crate::resolve;

/// Something wrong with one or more builds.
pub struct Problem {
    pub text: String,
    pub builds: Vec<String>,
    /// Which library is not listed where, if that is what is wrong.
    pub missing: Option<Missing>,
}

/// What is wrong with `builds`, all with the same `overrides`. Commands that make sources or flags run.
pub fn check(
    ws: &Workspace,
    builds: &[String],
    overrides: &BTreeMap<String, String>,
    options: &Options,
) -> Result<(Vec<Problem>, Report)> {
    let cache = Cache::open(&options.cache)?;
    let look = |runner: &Runner| {
        let mut problems: Vec<Problem> = Vec::new();
        runner.forget_problems();
        for build in builds {
            runner.missing.lock().unwrap().clear();
            for text in runner.check(build, overrides) {
                match problems.iter_mut().find(|problem| problem.text == text) {
                    Some(known) => known.builds.push(build.clone()),
                    None => {
                        let missing = runner.missing.lock().unwrap().iter().find(|m| m.text == text).cloned();
                        problems.push(Problem { text, builds: vec![build.clone()], missing });
                    }
                }
            }
        }
        Ok(problems)
    };
    let (problems, report, _) = session(ws, options, &cache, true, look)?;
    Ok((problems, report))
}

impl Runner<'_> {
    fn check(&self, build: &str, overrides: &BTreeMap<String, String>) -> Vec<String> {
        let plan = || {
            let mut resolved = resolve::resolve(self.ws, build, overrides)?;
            query::singly(&mut resolved);
            let mut targets = everything(self.ws, &resolved);
            // A product's program can be that of a dependency.
            let needs = resolved.products.keys().flat_map(|name| self.ws.products[name].needs(self.ws));
            targets.extend(needs.filter(|need| !targets.contains(need)).collect::<BTreeSet<_>>());
            self.plan(&Request { resolved, targets, products: vec![] })
        };
        let failed = plan().err();
        self.all_problems(failed.into_iter().collect())
    }
}
