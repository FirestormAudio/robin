//! Finds the sources of `import std`.
use crate::cache::{Cache, Kind};
use crate::files::{self, Hash};
use crate::graph::StdModules;
use crate::manifest::plain;
use crate::process::{Cmd, Long, run};
use crate::resolve::{Language, Resolved, Unit, link};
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
        let mut local_flags = vec!["-Wno-reserved-module-identifier".to_string()];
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
        Some("auto") => ask(resolved, toolchain, root, cache)?,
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

/// Asks clang for the manifest of the library the platform's flags choose.
fn ask(resolved: &Resolved, toolchain: &Toolchain, root: &Path, cache: &Cache) -> Result<String> {
    let llvm = resolved.platform_flags.iter().any(|f| f == "-stdlib=libc++") || cfg!(target_os = "macos");
    let name = if llvm { "libc++.modules.json" } else { "libstdc++.modules.json" };
    let mut args = toolchain.base_flags.clone();
    args.extend(resolved.platform_flags.iter().cloned());
    args.push(format!("-print-file-name={name}"));
    let id = toolchain.id.to_string();
    let clang = toolchain.clang.display().to_string();
    let mut parts = vec![b"std manifest".as_slice(), id.as_bytes(), clang.as_bytes()];
    parts.extend(args.iter().map(|a| a.as_bytes()));
    let key = Hash::of(&parts);
    if let Some(known) = cache.get::<String>(Kind::Actions, key)
        && root.join(&known).is_file()
    {
        return Ok(known);
    }
    let question = args.len() - 1;
    let mut ask = |text: String| -> Result<String> {
        args[question] = text;
        let (program, args) = (toolchain.clang.clone(), args.clone());
        let cmd = Cmd { program, args, cwd: root.into(), env: Default::default(), long: Long::File };
        Ok(String::from_utf8_lossy(&run(&cmd, root)?.stdout).trim().to_string())
    };
    // Which of these knows depends on the system and the library. Homebrew's clang does not look in its own folder.
    let places = [
        ask("-print-library-module-manifest-path".into())?,
        ask(format!("-print-file-name={name}"))?,
        format!("{}/lib/c++/{name}", link(&resolved.toolchain, "root")),
    ];
    let is_it = |place: &&String| files::name(&place.replace('\\', "/")) == name && root.join(place).is_file();
    let Some(real) = places.iter().find(is_it).and_then(|p| std::fs::canonicalize(root.join(p)).ok()).map(plain) else {
        fail!("toolchain `{}`: clang finds no {name}; name one with std.manifest", resolved.toolchain);
    };
    // Through the workspace's own link where possible, so that every checkout sees the same path.
    let home = link(&resolved.toolchain, "root");
    let inside = std::fs::canonicalize(root.join(&home))
        .ok()
        .and_then(|h| Some(real.strip_prefix(plain(h)).ok()?.to_path_buf()));
    let found = match inside {
        Some(rest) => format!("{home}/{}", rest.display()),
        None => real.display().to_string(),
    };
    let found = found.replace('\\', "/");
    cache.put(Kind::Actions, key, &found)?;
    Ok(found)
}
