//! Finds the sources of `import std`.
use crate::cache::Cache;
use crate::files;
use crate::graph::StdModules;
use crate::resolve::{Language, Resolved, Unit};
use crate::toolchain::Toolchain;
use crate::{Error, Result, fail};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct Manifest {
    modules: Vec<Module>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Module {
    logical_name: String,
    source_path: String,
    #[serde(default)]
    local_arguments: Arguments,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
struct Arguments {
    system_include_directories: Vec<String>,
}

/// The `std` modules a build can import. `command_outputs` are the files its std command made, if it has one.
pub fn find(
    resolved: &Resolved,
    toolchain: &Toolchain,
    root: &Path,
    cache: &Cache,
    command_outputs: &[String],
) -> Result<StdModules> {
    let Some(std) = &resolved.std else { return Ok(StdModules::default()) };
    let mut modules = Vec::new();
    let mut add = |name: &str, source: String, folders: Vec<String>| {
        let mut local_flags: Vec<String> = toolchain.compiler.std_flags().iter().map(|f| f.to_string()).collect();
        local_flags.extend(folders.into_iter().flat_map(|f| ["-isystem".to_string(), f]));
        let unit = Unit {
            library: "std".into(),
            source,
            language: Language::Cxx,
            context_flags: resolved.std_flags.clone(),
            local_flags,
            ..Unit::default()
        };
        modules.push((name.to_string(), unit));
    };
    if std.command.is_some() {
        for name in ["std", "std.compat"] {
            let file = format!("{name}.cppm");
            let Some(source) = command_outputs.iter().find(|o| files::name(o) == file) else {
                fail!("toolchain `{}`: its std command does not list {file} in its outputs", resolved.toolchain);
            };
            add(name, source.clone(), vec![]);
        }
        return Ok(StdModules { modules });
    }
    let path = match std.manifest.as_deref() {
        None => return Ok(StdModules::default()),
        Some("auto") => toolchain.std_manifest(&resolved.platform_flags, root, cache)?,
        Some(path) => path.to_string(),
    };
    let text =
        std::fs::read(root.join(&path)).map_err(|e| Error(format!("cannot read the std manifest {path}: {e}")))?;
    let manifest: Manifest =
        serde_json::from_slice(&text).map_err(|e| Error(format!("cannot read the std manifest {path}: {e}")))?;
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    for module in manifest.modules {
        let from_manifest = |p: &str| match Path::new(p).is_absolute() {
            true => files::normal(p),
            false => files::normal(&format!("{folder}/{p}")),
        };
        let folders = module.local_arguments.system_include_directories.iter().map(|d| from_manifest(d)).collect();
        add(&module.logical_name, from_manifest(&module.source_path), folders);
    }
    Ok(StdModules { modules })
}
