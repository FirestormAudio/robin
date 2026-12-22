//! Kinds of targets that a workspace defines itself, in Starlark. A rule cannot read files, run programs or see the
//! environment: all it can do is describe files and targets, from the attributes a robin.toml gives it.
use crate::files::{self, Hash};
use crate::{Error, Result, fail};
use serde_json::Value as Json;
use starlark::any::ProvidesStaticType;
use starlark::environment::{FrozenModule, Globals, GlobalsBuilder, LibraryExtension, Module};
use starlark::eval::{Evaluator, ReturnFileLoader};
use starlark::starlark_module;
use starlark::syntax::{AstModule, Dialect};
use starlark::values::dict::DictRef;
use starlark::values::none::NoneType;
use starlark::values::structs::StructRef;
use starlark::values::{OwnedFrozenValue, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// How many calls and rounds of loops one file or target may take, which is about a second's worth.
const STEPS: u64 = 5_000_000;
const MEMORY: usize = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Text,
    List,
    Source,
    Sources,
    Folders,
    Targets,
    Option,
}

pub struct Attribute {
    pub kind: Type,
    /// What it is if not given; without one, it has to be.
    pub default: Option<Json>,
}

pub struct Rule {
    pub attributes: BTreeMap<String, Attribute>,
    /// Patterns of files that some target has to have as a source.
    pub must_be_claimed: Vec<String>,
    value: OwnedFrozenValue,
}

pub struct Rules {
    pub all: BTreeMap<String, Rule>,
    globals: Globals,
    prelude: FrozenModule,
}

/// What a rule described.
#[derive(Default, Debug, ProvidesStaticType)]
pub struct Made {
    /// Files to write, by their paths from the root.
    pub files: RefCell<BTreeMap<String, String>>,
    /// The settings of its targets, as a robin.toml would have them: by kind, then by name.
    pub targets: RefCell<toml::Table>,
}

#[starlark_module]
fn natives(builder: &mut GlobalsBuilder) {
    /// Describes a file, and returns its path, which depends on what is in it.
    fn robin_write(name: &str, text: &str, eval: &mut Evaluator) -> starlark::Result<String> {
        if files::join("", name).as_deref() != Some(name) || name.contains(['{', '\\', ':']) {
            return Err(mistake(format!("`{name}` cannot be the name of a file; use one like `folder/x.cpp`")));
        }
        let hash = Hash::of(&[name.as_bytes(), text.as_bytes()]).to_string();
        let path = format!(".robin/gen/{}/{name}", &hash[..16]);
        made(eval)?.files.borrow_mut().insert(path.clone(), text.to_string());
        Ok(path)
    }

    fn robin_target(kind: &str, name: &str, settings: Value, eval: &mut Evaluator) -> starlark::Result<NoneType> {
        let settings = settings.to_json_value().map_err(|e| mistake(format!("{kind} `{name}`: {e}")))?;
        let settings = to_toml(settings).ok_or_else(|| mistake(format!("{kind} `{name}` has a setting of None")))?;
        let mut targets = made(eval)?.targets.borrow_mut();
        let toml::Value::Table(targets) = targets.entry(kind).or_insert(toml::Table::new().into()) else {
            unreachable!("only tables are put there");
        };
        if targets.insert(name.to_string(), settings).is_some() {
            return Err(mistake(format!("there are two {kind} targets `{name}`")));
        }
        Ok(NoneType)
    }
}

fn mistake(message: String) -> starlark::Error {
    starlark::Error::new_other(Error(message))
}

fn made<'a>(eval: &Evaluator<'_, 'a, '_>) -> starlark::Result<&'a Made> {
    let made = eval.extra.and_then(|extra| extra.downcast_ref::<Made>());
    made.ok_or_else(|| mistake("this works only while a rule makes a target".into()))
}

/// TOML has no null, so a setting of None is as if not given.
fn to_toml(value: Json) -> Option<toml::Value> {
    Some(match value {
        Json::Null => return None,
        Json::Bool(b) => b.into(),
        Json::Number(n) => n.as_i64().map(toml::Value::from).or(n.as_f64().map(toml::Value::from))?,
        Json::String(s) => s.into(),
        Json::Array(all) => toml::Value::Array(all.into_iter().map(to_toml).collect::<Option<_>>()?),
        Json::Object(all) => toml::Value::Table(all.into_iter().filter_map(|(k, v)| Some((k, to_toml(v)?))).collect()),
    })
}

/// An evaluator that cannot go on forever.
fn limited<'v, 'a, 'e: 'a>(module: &'a Module<'v>) -> starlark::Result<Evaluator<'v, 'a, 'e>> {
    let mut eval = Evaluator::new(module);
    eval.set_max_tick_count(STEPS).map_err(starlark::Error::new_other)?;
    eval.set_max_heap_size(MEMORY).map_err(starlark::Error::new_other)?;
    Ok(eval)
}

fn shown(e: starlark::Error) -> Error {
    Error(format!("{e:#}").trim_end().to_string())
}

impl Rules {
    /// The rules in `rule_files`, whose paths are from the root.
    pub fn load(root: &Path, rule_files: &[String]) -> Result<Rules> {
        let globals =
            GlobalsBuilder::extended_by(&[LibraryExtension::StructType, LibraryExtension::Print]).with(natives).build();
        let prelude = evaluate("rules.star", include_str!("rules.star"), &globals, None, &HashMap::new())?;
        let mut rules = Rules { all: BTreeMap::new(), globals, prelude };
        let mut modules = BTreeMap::new();
        for file in rule_files {
            let Some(path) = files::join("", file) else { fail!("rules: `{file}` is outside the workspace") };
            rules.module(root, &path, &mut modules, &mut Vec::new())?;
            let module = &modules[&path];
            for name in module.names() {
                let value = module.get(&name).map_err(|e| Error(format!("{path}: {e}")))?;
                let Some(rule) = read_rule(value).map_err(|e| Error(format!("{path}: rule `{name}`: {e}")))? else {
                    continue;
                };
                if rules.all.insert(name.as_str().to_string(), rule).is_some() {
                    fail!("{path}: there is already a rule `{}`", name.as_str());
                }
            }
        }
        Ok(rules)
    }

    /// Evaluates the file `path` after those it loads.
    fn module(
        &self,
        root: &Path,
        path: &str,
        done: &mut BTreeMap<String, FrozenModule>,
        loading: &mut Vec<String>,
    ) -> Result<()> {
        if done.contains_key(path) {
            return Ok(());
        }
        loading.push(path.to_string());
        if loading.iter().filter(|p| *p == path).count() > 1 {
            fail!("rule files load each other: {}", loading.join(" -> "));
        }
        let text = std::fs::read_to_string(root.join(path)).map_err(|e| Error(format!("{path}: {e}")))?;
        let ast = AstModule::parse(path, text.clone(), &Dialect::Standard).map_err(shown)?;
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let mut loaded = HashMap::new();
        for load in ast.loads() {
            let Some(other) = files::join(dir, load.module_id) else {
                fail!("{path}: `{}` is outside the workspace", load.module_id);
            };
            self.module(root, &other, done, loading)?;
            loaded.insert(load.module_id.to_string(), done[&other].clone());
        }
        loading.pop();
        done.insert(path.to_string(), evaluate(path, &text, &self.globals, Some(&self.prelude), &loaded)?);
        Ok(())
    }

    /// What `rule` makes of a target `name` in `folder`. `options` are the attributes that name an option.
    pub fn call(
        &self,
        rule: &Rule,
        name: &str,
        folder: &str,
        attributes: serde_json::Map<String, Json>,
        options: Vec<String>,
    ) -> Result<Made> {
        let made = Made::default();
        let function = self.prelude.get("call_rule").map_err(|e| Error(e.to_string()))?;
        let done = Module::with_temp_heap(|module| {
            let heap = module.heap();
            let args = [
                heap.access_owned_frozen_value(&rule.value),
                heap.alloc(name),
                heap.alloc(folder),
                heap.alloc(attributes),
                heap.alloc(options),
            ];
            let mut eval = limited(&module)?;
            eval.extra = Some(&made);
            eval.eval_function(heap.access_owned_frozen_value(&function), &args, &[])?;
            starlark::Result::Ok(())
        });
        done.map_err(shown)?;
        Ok(made)
    }
}

fn evaluate(
    path: &str,
    text: &str,
    globals: &Globals,
    prelude: Option<&FrozenModule>,
    loaded: &HashMap<String, FrozenModule>,
) -> Result<FrozenModule> {
    let ast = AstModule::parse(path, text.to_string(), &Dialect::Standard).map_err(shown)?;
    let modules = loaded.iter().map(|(name, module)| (name.as_str(), module)).collect();
    let loader = ReturnFileLoader { modules: &modules };
    Module::with_temp_heap(|module| {
        if let Some(prelude) = prelude {
            module.import_public_symbols(prelude);
        }
        {
            let mut eval = limited(&module).map_err(shown)?;
            eval.set_loader(&loader);
            eval.eval_module(ast, globals).map_err(shown)?;
        }
        module.freeze().map_err(|e| Error(format!("{path}: {e:?}")))
    })
}

/// None if `value` is not a rule but something else that a file defines.
fn read_rule(value: OwnedFrozenValue) -> Result<Option<Rule>> {
    let (mut attributes, mut must_be_claimed) = (BTreeMap::new(), Vec::new());
    {
        let Some(fields) = StructRef::from_value(value.value()) else { return Ok(None) };
        let fields: BTreeMap<&str, Value> = fields.iter().map(|(name, value)| (name.as_str(), value)).collect();
        if !fields.contains_key("is_rule") {
            return Ok(None);
        }
        let Some(attrs) = DictRef::from_value(fields["attrs"]) else { fail!("`attrs` must be a dict") };
        for (name, attribute) in attrs.iter() {
            let Some(name) = name.unpack_str() else { fail!("the keys of `attrs` must be strings") };
            let json = attribute.to_json_value().map_err(|e| Error(format!("attribute `{name}`: {e}")))?;
            let kind = match json["type"].as_str() {
                Some("text") => Type::Text,
                Some("list") => Type::List,
                Some("source") => Type::Source,
                Some("sources") => Type::Sources,
                Some("folders") => Type::Folders,
                Some("targets") => Type::Targets,
                Some("option") => Type::Option,
                _ => fail!("attribute `{name}` must be made with `attr`, such as `attr.text()`"),
            };
            let default = Some(json["default"].clone()).filter(|d| !d.is_null());
            attributes.insert(name.to_string(), Attribute { kind, default });
        }
        let patterns = fields["must_be_claimed"].to_json_value().ok();
        let Some(patterns) = patterns.and_then(|p| serde_json::from_value(p).ok()) else {
            fail!("`must_be_claimed` must be a list of strings");
        };
        must_be_claimed.extend::<Vec<String>>(patterns);
    }
    Ok(Some(Rule { attributes, must_be_claimed, value }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_rules_among_other_names() {
        let dir = tempfile::tempdir().unwrap();
        let text = "def _x(ctx):\n    pass\nx = rule(implementation = _x, attrs = {\"a\": attr.text(\"b\")})\ny = 1\nz = struct(a = 1)\n";
        std::fs::write(dir.path().join("r.star"), text).unwrap();
        let rules = Rules::load(dir.path(), &["r.star".into()]).unwrap();
        assert_eq!(rules.all.keys().collect::<Vec<_>>(), ["x"]);
        assert_eq!(rules.all["x"].attributes["a"].default, Some("b".into()));
    }
}
