//! Adds to robin.toml files what `robin check` finds missing.
use crate::exec::Report;
use crate::exec::check::Problem;
use crate::files::write_whole;
use crate::manifest::{Declared, Workspace};
use crate::{Error, Result, fail, layout, resolve};
use std::collections::{BTreeMap, BTreeSet};
use toml_edit::{Array, DocumentMut, Value};

/// What was left when nothing more could be added.
pub struct Fixed {
    pub problems: Vec<Problem>,
    /// Of the last look.
    pub report: Report,
    /// Why a library could not be added to a target, by the target and then the library.
    pub refused: BTreeMap<(String, String), Error>,
}

/// Adds each library that is missing to the robin.toml of the target that needs it, for as long as there are more.
/// `look` finds the problems of a workspace and `load` reads it again. What makes that fail, or makes a build wrong that
/// was not, is undone.
pub fn fix(
    mut ws: Workspace,
    overrides: &BTreeMap<String, String>,
    look: impl Fn(&Workspace) -> Result<(Vec<Problem>, Report)>,
    load: impl Fn() -> Result<Workspace>,
) -> Result<Fixed> {
    let mut refused = BTreeMap::new();
    let mut tried = BTreeSet::new();
    loop {
        let (problems, report) = look(&ws)?;
        let before = tried.clone();
        let mut is_changed = false;
        for missing in problems.iter().filter_map(|problem| problem.missing.as_ref()) {
            let (target, provider) = (&missing.target, &missing.provider);
            let key = (target.clone(), provider.clone());
            let Declared { file, kind, name } = ws.libraries[target].declared.clone();
            if !tried.insert(key.clone()) {
                // It was added, and a rule did not pass it on.
                if before.contains(&key) {
                    let why = || Error(format!("{file}: `deps` of `{kind}.{name}` lists it already"));
                    refused.entry(key).or_insert_with(why);
                }
                continue;
            }
            match add(&ws, target, provider, overrides, &load) {
                Ok(changed) => {
                    ws = changed;
                    is_changed = true;
                    eprintln!("{file}: {kind} `{name}` now lists `{provider}`");
                }
                Err(e) => _ = refused.insert(key, e),
            }
        }
        if !is_changed {
            return Ok(Fixed { problems, report, refused });
        }
    }
}

/// Adds `provider` to what `target` lists, and returns the workspace as it is then. Changes nothing if it fails.
fn add(
    ws: &Workspace,
    target: &str,
    provider: &str,
    overrides: &BTreeMap<String, String>,
    load: impl Fn() -> Result<Workspace>,
) -> Result<Workspace> {
    let Declared { file, kind, name } = &ws.libraries[target].declared;
    if layout::is_own(file) {
        fail!("{file} is not the workspace's own");
    }
    let cannot_read = |e| Error(format!("cannot read {file}: {e}"));
    // The file itself, if this is a link to it.
    let path = ws.root.join(file).canonicalize().map_err(cannot_read)?;
    let before = std::fs::read_to_string(&path).map_err(cannot_read)?;
    let after = with_dep(&before, kind, name, provider).map_err(|e| Error(format!("{file}: {e}")))?;
    let aside = path.with_added_extension(std::process::id().to_string());
    let wrong = wrong_builds(ws, overrides);
    write_whole(&path, after.as_bytes(), &aside)?;
    let changed = load().and_then(|changed| {
        match wrong_builds(&changed, overrides).into_iter().find(|(build, _)| !wrong.contains_key(build)) {
            Some((_, e)) => Err(e),
            None => Ok(changed),
        }
    });
    if changed.is_err() {
        write_whole(&path, before.as_bytes(), &aside)?;
    }
    changed
}

/// The builds that contradict themselves, each with what is wrong.
fn wrong_builds(ws: &Workspace, overrides: &BTreeMap<String, String>) -> BTreeMap<String, Error> {
    ws.builds.keys().filter_map(|b| Some((b.clone(), resolve::resolve(ws, b, overrides).err()?))).collect()
}

/// `text`, a robin.toml, with `dep` added to the `deps` of `[kind.name]`.
pub fn with_dep(text: &str, kind: &str, name: &str, dep: &str) -> Result<String> {
    let mut document: DocumentMut = text.parse().map_err(|e| Error(format!("{e}")))?;
    let Some(item) = document.get_mut(kind).and_then(|kind| kind.get_mut(name)) else {
        fail!("there is no table `{kind}.{name}`")
    };
    if let Some(table) = item.as_inline_table_mut()
        && !table.contains_key("deps")
    {
        // The space before the brace is kept with the last value.
        let last = table.iter_mut().last().map(|(_, value)| value.decor_mut());
        let space = last.and_then(|decor| Some((decor.suffix()?.as_str()?.to_string(), decor.set_suffix("")).0));
        table.insert("deps", Value::from(Array::new()).decorated(" ", space.unwrap_or_default()));
    }
    let Some(table) = item.as_table_like_mut() else { fail!("`{kind}.{name}` is not a table") };
    let Some(list) = table.entry("deps").or_insert(toml_edit::value(Array::new())).as_array_mut() else {
        fail!("`deps` is not a list")
    };
    if list.iter().any(|entry| entry.as_str() == Some(dep)) {
        return Ok(text.into());
    }
    push(list, dep);
    // The parser makes every line end a plain one.
    let after = document.to_string();
    Ok(if text.contains("\r\n") { after.replace("\r\n", "\n").replace('\n', "\r\n") } else { after })
}

/// Adds `entry` on a line of its own if the last one has its own.
fn push(list: &mut Array, entry: &str) {
    let text = |raw: Option<&toml_edit::RawString>| raw.and_then(|raw| raw.as_str()).unwrap_or_default().to_string();
    let after = text(Some(list.trailing()));
    let Some(last) = list.iter_mut().last() else { return list.push(entry) };
    let before = text(last.decor().prefix());
    let Some((_, indent)) = before.rsplit_once('\n') else { return list.push(entry) };
    // A comment after the last entry stays in its line. The line with the bracket is the last of what follows.
    let follows = text(last.decor().suffix()) + &after;
    last.decor_mut().set_suffix("");
    let (comment, end) = follows.rsplit_once('\n').unwrap_or((&follows, ""));
    let new = Value::from(entry).decorated(format!("{comment}\n{indent}"), "");
    list.push_formatted(new);
    list.set_trailing(format!("\n{end}"));
    list.set_trailing_comma(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn becomes(before: &str, after: &str) {
        assert_eq!(with_dep(before, "library", "x", "new").unwrap(), after);
        assert_eq!(with_dep(after, "library", "x", "new").unwrap(), after, "it is listed already");
    }

    #[test]
    fn a_list_on_one_line_stays_on_it() {
        becomes("[library.x]\ndeps = [\"a\"] # why\n", "[library.x]\ndeps = [\"a\", \"new\"] # why\n");
        becomes("[library.x]\ndeps = []\n", "[library.x]\ndeps = [\"new\"]\n");
    }

    #[test]
    fn a_list_with_lines_gets_another() {
        becomes(
            "[library.x]\ndeps = [\n    \"a\", # first\n]\n",
            "[library.x]\ndeps = [\n    \"a\", # first\n    \"new\",\n]\n",
        );
        becomes(
            "[library.x]\ndeps = [\n    # both\n    \"a\",\n    \"b\" # last\n]\nflags = []\n",
            "[library.x]\ndeps = [\n    # both\n    \"a\",\n    \"b\", # last\n    \"new\",\n]\nflags = []\n",
        );
    }

    #[test]
    fn a_target_without_a_list_gets_one() {
        becomes(
            "[library.x]\nsources = [\"a\"]\n\n[library.x.when.arm]\nflags = []\n",
            "[library.x]\nsources = [\"a\"]\ndeps = [\"new\"]\n\n[library.x.when.arm]\nflags = []\n",
        );
    }

    #[test]
    fn dotted_keys_stay_dotted() {
        becomes("[library]\nx.deps = []\n", "[library]\nx.deps = [\"new\"]\n");
        becomes(
            "[library]\nx.sources = [\"a\"]\ny.sources = [\"b\"]\n",
            "[library]\nx.sources = [\"a\"]\nx.deps = [\"new\"]\ny.sources = [\"b\"]\n",
        );
    }

    #[test]
    fn a_table_that_is_not_there_is_an_error() {
        assert!(with_dep("[library.y]\n", "library", "x", "new").is_err());
    }

    #[test]
    fn line_ends_stay() {
        let lines = "[library.x]\r\ndeps = [\r\n    \"a\", # first\r\n]\r\n";
        let new = "[library.x]\r\ndeps = [\r\n    \"a\", # first\r\n    \"new\",\r\n]\r\n";
        assert_eq!(with_dep(lines, "library", "x", "new").unwrap(), new);
        let none = "[library.x]\r\nsources = []\r\n";
        let new = "[library.x]\r\nsources = []\r\ndeps = [\"new\"]\r\n";
        assert_eq!(with_dep(none, "library", "x", "new").unwrap(), new);
    }

    #[test]
    fn a_table_on_one_line() {
        let new = "[library]\nx = { sources = [\"a\"], deps = [\"new\"] }\n";
        assert_eq!(with_dep("[library]\nx = { sources = [\"a\"] }\n", "library", "x", "new").unwrap(), new);
    }
}
