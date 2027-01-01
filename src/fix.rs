//! Adds to robin.toml files what `robin check` finds missing.
use crate::exec::Report;
use crate::exec::check::Problem;
use crate::files::rewrite;
use crate::manifest::{Declared, Workspace};
use crate::{Error, Result, fail, layout, resolve};
use std::collections::{BTreeMap, BTreeSet};
use toml_edit::{Array, Document, Item, Key, TableLike, Value};

/// What was left when nothing more could be added.
pub struct Fixed {
    pub problems: Vec<Problem>,
    /// Of the last look.
    pub report: Report,
    /// Why a library could not be added to a target, by the target and then the library.
    pub refused: BTreeMap<(String, String), Error>,
}

/// Adds each library that is missing to the robin.toml of the target that needs it, for as long as there are more.
/// `look` finds the problems of a workspace, and `load` reads it with another text for one of its files. What makes
/// that fail, or makes a build wrong that was not, is not written.
pub fn fix(
    mut ws: Workspace,
    overrides: &BTreeMap<String, String>,
    look: impl Fn(&Workspace) -> Result<(Vec<Problem>, Report)>,
    load: impl Fn(&str, &str) -> Result<Workspace>,
) -> Result<Fixed> {
    let mut refused = BTreeMap::new();
    let mut tried = BTreeSet::new();
    loop {
        let (problems, report) = look(&ws)?;
        let mut is_changed = false;
        for missing in problems.iter().filter_map(|problem| problem.missing.as_ref()) {
            let (target, provider) = (&missing.target, &missing.provider);
            if !tried.insert((target.clone(), provider.clone())) {
                continue;
            }
            match add(&ws, target, provider, overrides, &load) {
                Ok(Some(changed)) => {
                    ws = changed;
                    is_changed = true;
                    let Declared { file, kind, name, .. } = &ws.libraries[target].declared;
                    eprintln!("{file}: {kind} `{name}` now lists `{provider}`");
                }
                // Another target of the same rule got it in this round.
                Ok(None) => {}
                Err(e) => _ = refused.insert((target.clone(), provider.clone()), e),
            }
        }
        if !is_changed {
            return Ok(Fixed { problems, report, refused });
        }
    }
}

/// Adds `provider` to what `target` lists, and returns the workspace as it is then, or None if it was added for another
/// target already. The file is written last, so it is never wrong, even if the run is stopped.
fn add(
    ws: &Workspace,
    target: &str,
    provider: &str,
    overrides: &BTreeMap<String, String>,
    load: impl Fn(&str, &str) -> Result<Workspace>,
) -> Result<Option<Workspace>> {
    let library = &ws.libraries[target];
    let Declared { file, kind, name, .. } = &library.declared;
    let cannot_read = |e| Error(format!("cannot read {file}: {e}"));
    // The file itself, if this is a link to it.
    let path = ws.root.join(file).canonicalize().map_err(cannot_read)?;
    let root = ws.root.canonicalize().map_err(cannot_read)?;
    if layout::is_own(file) || path.starts_with(root.join(".robin")) {
        fail!("{file} is not the workspace's own");
    }
    if path.metadata().map_err(cannot_read)?.permissions().readonly() {
        fail!("{file} is read-only");
    }
    let before = std::fs::read_to_string(&path).map_err(cannot_read)?;
    let after = with_dep(&before, &library.declared, provider).map_err(|e| Error(format!("{file}: {e}")))?;
    if after == before && library.settings.deps.iter().any(|dep| dep == provider) {
        return Ok(None);
    }
    let changed = load(file, &after)?;
    if changed.libraries.get(target).is_none_or(|changed| changed.settings == library.settings) {
        fail!("{file}: {kind} `{name}` does not pass its `deps` on to `{target}`");
    }
    let wrong = wrong_builds(ws, overrides);
    if let Some((_, e)) = wrong_builds(&changed, overrides).into_iter().find(|(build, _)| !wrong.contains_key(build)) {
        return Err(e);
    }
    rewrite(&path, after.as_bytes(), &path.with_added_extension(std::process::id().to_string()))?;
    Ok(Some(changed))
}

/// The builds that contradict themselves, each with what is wrong.
fn wrong_builds(ws: &Workspace, overrides: &BTreeMap<String, String>) -> BTreeMap<String, Error> {
    ws.builds.keys().filter_map(|b| Some((b.clone(), resolve::resolve(ws, b, overrides).err()?))).collect()
}

/// `text`, a robin.toml, with `dep` added to the `deps` of the table `to`. All else in it stays byte for byte.
pub fn with_dep(text: &str, to: &Declared, dep: &str) -> Result<String> {
    let Declared { kind, name, deps, .. } = to;
    let (mark, text) = text.split_at(if text.starts_with('\u{feff}') { 3 } else { 0 });
    let document = Document::parse(text).map_err(|e| Error(format!("{e}")))?;
    let found = document.get(kind).and_then(|kind| Some((kind, kind.get(name)?)));
    let Some((above, item)) = found else { fail!("there is no table `{kind}.{name}`") };
    let Some(table) = item.as_table_like() else { fail!("`{kind}.{name}` is not a table") };
    let (at, new) = match table.get("deps").map(Item::as_array) {
        Some(None) => fail!("`deps` is not a list"),
        Some(Some(list)) if list.iter().any(|entry| entry.as_str() == Some(dep)) => (0, String::new()),
        Some(Some(list)) => return Ok(format!("{mark}{}", with_entry(text, list, &quoted(dep)))),
        // Without those of the rule, the table would lose what it has by default.
        None => {
            let all: Vec<String> = deps.iter().map(|dep| quoted(dep)).chain([quoted(dep)]).collect();
            new_list(text, above, item, to, &format!("deps = [{}]", all.join(", ")))
        }
    };
    Ok(format!("{mark}{}{new}{}", &text[..at], &text[at..]))
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// Where the values of `table` end in the text, if it has any.
fn end(table: &dyn TableLike) -> Option<usize> {
    let of_item = |item: &Item| match item.as_table_like() {
        Some(inner) if inner.is_dotted() => end(inner),
        _ => item.as_value()?.span().map(|span| span.end),
    };
    table.iter().filter_map(|(_, item)| of_item(item)).max()
}

/// The line end that `text` has last, or a plain one.
fn line_end(text: &str) -> &'static str {
    let line = text.rfind('\n').map_or("", |at| &text[..at]);
    if line.ends_with('\r') { "\r\n" } else { "\n" }
}

/// Where to put `setting` into `item`, a table in the table `above`, and how it is written there.
fn new_list(text: &str, above: &Item, item: &Item, to: &Declared, setting: &str) -> (usize, String) {
    let last = item.as_table_like().and_then(end);
    let header = item.as_table().filter(|table| !table.is_implicit() && !table.is_dotted()).and_then(|t| t.span());
    if let Some(span) = item.as_inline_table().filter(|table| !table.is_dotted()).and_then(|table| table.span()) {
        return match last {
            Some(last) => (last, format!(", {setting}")),
            None => (span.start + 1, format!(" {setting} ")),
        };
    }
    // Only tables within it are there.
    let Some(after) = last.or(header.map(|span| span.end)) else {
        let eol = line_end(text);
        let gap = if text.ends_with('\n') { eol.to_string() } else { eol.repeat(2) };
        let (kind, name) = (Key::new(&to.kind), Key::new(&to.name));
        return (text.len(), format!("{gap}[{kind}.{name}]{eol}{setting}{eol}"));
    };
    let is_dotted = |item: &Item| item.as_table_like().is_some_and(|table| table.is_dotted());
    let mut keys = String::new();
    if is_dotted(item) {
        keys = format!("{}.", Key::new(&to.name));
        if is_dotted(above) {
            keys = format!("{}.{keys}", Key::new(&to.kind));
        }
    }
    let at = text[after..].find('\n').map_or(text.len(), |at| after + at + 1);
    let eol = line_end(&text[..at]);
    let gap = if text[..at].ends_with('\n') { "" } else { eol };
    (at, format!("{gap}{keys}{setting}{eol}"))
}

/// `text` with `entry` added to `list`, on a line of its own if the last one has its own.
fn with_entry(text: &str, list: &Array, entry: &str) -> String {
    let span = list.span().expect("it was read from the text");
    let (open, close) = (span.start + 1, span.end - 1);
    let put = |at: usize, new: &str, rest: usize| format!("{}{new}{}", &text[..at], &text[rest..]);
    let last = list.iter().last().and_then(|last| last.span());
    let Some(last) = last else {
        // There may be a comment.
        return match text[open..close].rfind('\n') {
            Some(line) if !text[open..close].trim().is_empty() => {
                let line = open + line + 1;
                put(line, &format!("    {entry},{}", line_end(&text[..line])), line)
            }
            _ => put(open, entry, close),
        };
    };
    let line = text[..last.start].rfind('\n').map_or(0, |at| at + 1);
    let indent = &text[line..last.start];
    if !indent.trim().is_empty() {
        return put(last.end, &format!(", {entry}"), last.end);
    }
    let eol = line_end(&text[..line]);
    // What follows the last entry: a comma, and comments that stay where they are.
    let rest = &text[last.end..close];
    let has_comma = rest.lines().any(|line| line.split('#').next().is_some_and(|code| code.contains(',')));
    let comma = if has_comma { "" } else { "," };
    match rest.rfind('\n') {
        Some(line) => {
            let line = last.end + line + 1;
            format!("{}{comma}{}{indent}{entry},{eol}{}", &text[..last.end], &text[last.end..line], &text[line..])
        }
        None => put(last.end, &format!(",{eol}{indent}{entry}"), last.end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x() -> Declared {
        Declared { file: "robin.toml".into(), kind: "library".into(), name: "x".into(), deps: vec![] }
    }

    fn becomes(before: &str, after: &str) {
        assert_eq!(with_dep(before, &x(), "new").unwrap(), after);
        assert_eq!(with_dep(after, &x(), "new").unwrap(), after, "it is listed already");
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
        assert!(with_dep("[library.y]\n", &x(), "new").is_err());
    }

    #[test]
    fn line_ends_stay() {
        let lines = "[library.x]\r\ndeps = [\r\n    \"a\", # first\r\n]\r\n";
        let new = "[library.x]\r\ndeps = [\r\n    \"a\", # first\r\n    \"new\",\r\n]\r\n";
        assert_eq!(with_dep(lines, &x(), "new").unwrap(), new);
        let none = "[library.x]\r\nsources = []\r\n";
        let new = "[library.x]\r\nsources = []\r\ndeps = [\"new\"]\r\n";
        assert_eq!(with_dep(none, &x(), "new").unwrap(), new);
    }

    #[test]
    fn a_table_on_one_line() {
        let new = "[library]\nx = { sources = [\"a\"], deps = [\"new\"] }\n";
        assert_eq!(with_dep("[library]\nx = { sources = [\"a\"] }\n", &x(), "new").unwrap(), new);
    }

    #[test]
    fn all_else_stays_as_it_is() {
        becomes("[library.x]\ndeps = [ \"a\" ]\n", "[library.x]\ndeps = [ \"a\", \"new\" ]\n");
        becomes("[library.x]\ndeps = [\"a\",]\n", "[library.x]\ndeps = [\"a\", \"new\",]\n");
        becomes("[library.x]\ndeps = [\"a\" # why\n]\n", "[library.x]\ndeps = [\"a\", \"new\" # why\n]\n");
        becomes("[library.x]\ndeps = [ ]\n", "[library.x]\ndeps = [\"new\"]\n");
        becomes(
            "[library.x]\ndeps = [\n    # none, yet\n]\n",
            "[library.x]\ndeps = [\n    # none, yet\n    \"new\",\n]\n",
        );
        becomes("[library.x]\ndeps = [\"a\",\n  \"b\"]\n", "[library.x]\ndeps = [\"a\",\n  \"b\",\n  \"new\"]\n");
        becomes("\u{feff}[library.x]\ndeps = [\"a\"]\n", "\u{feff}[library.x]\ndeps = [\"a\", \"new\"]\n");
        becomes(
            "# one\r\n[library.x]\ndeps = [\n  \"a\",\n]\n# two\r\n",
            "# one\r\n[library.x]\ndeps = [\n  \"a\",\n  \"new\",\n]\n# two\r\n",
        );
    }

    #[test]
    fn a_list_is_added_wherever_the_table_is() {
        becomes("[library.x]", "[library.x]\ndeps = [\"new\"]\n");
        becomes("[library.x] # why\n[library.y]\n", "[library.x] # why\ndeps = [\"new\"]\n[library.y]\n");
        becomes(
            "[library.x]\nsources = [\n  \"a\",\n] # all\npublic.flags = []\n# end\n",
            "[library.x]\nsources = [\n  \"a\",\n] # all\npublic.flags = []\ndeps = [\"new\"]\n# end\n",
        );
        becomes("library.x.sources = []\n", "library.x.sources = []\nlibrary.x.deps = [\"new\"]\n");
        becomes("[library]\nx.public.flags = []\n", "[library]\nx.public.flags = []\nx.deps = [\"new\"]\n");
        becomes("[library]\nx = {}\n", "[library]\nx = { deps = [\"new\"] }\n");
        becomes("library = { x = { use = [] } }\n", "library = { x = { use = [], deps = [\"new\"] } }\n");
        becomes(
            "[library.x.when.arm]\nsources = []\n",
            "[library.x.when.arm]\nsources = []\n\n[library.x]\ndeps = [\"new\"]\n",
        );
    }

    #[test]
    fn a_name_is_quoted_if_it_has_to_be() {
        let to = Declared { name: "x.y".into(), deps: vec!["by \"rule\"".into()], ..x() };
        let new = with_dep("[library]\n\"x.y\".sources = []\n", &to, "new").unwrap();
        assert!(new.starts_with("[library]\n\"x.y\".sources = []\n\"x.y\".deps = ["), "{new}");
        let read: toml::Table = new.parse().unwrap();
        assert_eq!(read["library"]["x.y"]["deps"], toml::Value::from(vec!["by \"rule\"", "new"]));
    }
}
