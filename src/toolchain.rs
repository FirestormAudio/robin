//! Finds a toolchain and gives it a path that is the same in every checkout.
use crate::cache::{Cache, Kind};
use crate::files::{Files, Hash};
use crate::manifest::Workspace;
use crate::process::{Cmd, run};
use crate::resolve::{expand, link};
use crate::{Error, Result, fail};
use std::path::{Path, PathBuf};

pub struct Toolchain {
    /// What the compiler is, wherever it is installed.
    pub id: Hash,
    pub clang: PathBuf,
    pub scan_deps: PathBuf,
    pub ar: PathBuf,
    /// Given to every compile.
    pub base_flags: Vec<String>,
}

/// The oldest clang Robin supports.
const OLDEST: (u32, u32) = (23, 1);

pub fn open(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let in_toolchain = |e: Error| Error(format!("toolchain `{name}`: {e}"));
    open_named(ws, name, files, cache).map_err(in_toolchain)
}

fn open_named(ws: &Workspace, name: &str, files: &Files, cache: &Cache) -> Result<Toolchain> {
    let spec = &ws.toolchains[name];
    let from_env = spec.root_env.as_ref().and_then(|v| std::env::var(v).ok()).filter(|v| !v.is_empty());
    let root = real(&ws.root.join(from_env.as_ref().unwrap_or(&spec.root)))?;
    make_link(&ws.root.join(link(name, "root")), &root)?;
    for (folder, target) in &spec.links {
        make_link(&ws.root.join(link(name, folder)), &real(&ws.root.join(target))?)?;
    }

    let program = |tool: &str| root.join("bin").join(format!("{tool}{}", std::env::consts::EXE_SUFFIX));
    let (clang, scan_deps, ar) = (program("clang++"), program("clang-scan-deps"), program("llvm-ar"));
    for tool in [&clang, &scan_deps, &ar] {
        if !tool.is_file() {
            fail!("there is no {}", tool.display());
        }
    }

    // A distribution's clang is a small program around shared libraries, so those are part of what it is.
    let mut parts = vec![clang.clone(), scan_deps.clone(), ar.clone()];
    if let Ok(entries) = std::fs::read_dir(root.join("lib")) {
        let library = |n: &str| {
            (n.starts_with("libLLVM") || n.starts_with("libclang-cpp")) && (n.contains(".so") || n.ends_with(".dylib"))
        };
        let mut found: Vec<PathBuf> =
            entries.flatten().filter(|e| e.file_name().to_str().is_some_and(library)).map(|e| e.path()).collect();
        found.retain(|p| p.is_file());
        found.sort();
        parts.extend(found);
    }
    let mut id = Vec::new();
    for part in &parts {
        id.push(files.hash(text(part)?)?.to_string());
    }
    let id = Hash::of(&id.iter().map(|h| h.as_bytes()).collect::<Vec<_>>());

    // The two questions cost a process each, and the answers only change with the compiler.
    let key = Hash::of(&[b"toolchain", id.to_string().as_bytes(), text(&root)?.as_bytes()]);
    let (version, resources) = match cache.get::<(String, String)>(Kind::Actions, key) {
        Some(known) => known,
        None => {
            let ask = |question: &str| -> Result<String> {
                let args = vec!["--no-default-config".into(), question.into()];
                let cmd = Cmd { program: clang.clone(), args, cwd: ws.root.clone(), env: Default::default() };
                let done = run(&cmd, &ws.root)?;
                if !done.ok {
                    fail!("{} {question} failed: {}", clang.display(), String::from_utf8_lossy(&done.stderr));
                }
                Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
            };
            let known = (ask("--version")?, ask("-print-resource-dir")?);
            check_version(&known.0).map_err(|e| Error(format!("{} is {e}", clang.display())))?;
            cache.put(Kind::Actions, key, &known)?;
            known
        }
    };
    check_version(&version).map_err(|e| Error(format!("{} is {e}", clang.display())))?;

    let resources = std::fs::canonicalize(&resources).map(crate::manifest::plain).unwrap_or(resources.into());
    let resources = match resources.strip_prefix(&root) {
        Ok(inside) => format!("{}/{}", link(name, "root"), text(inside)?.replace('\\', "/")),
        Err(_) => text(&resources)?.to_string(),
    };
    let mut base_flags: Vec<String> =
        ["--no-default-config", "-resource-dir", &resources, "-Xclang", "-fmodule-file-home-is-cwd"]
            .map(String::from)
            .into();
    base_flags.push("-fdebug-compilation-dir=.".into());
    let folder = |text: &str| expand(text, |n| (n == "root" || spec.links.contains_key(n)).then(|| link(name, n)));
    match spec.sysroot.as_deref() {
        None => {}
        Some("xcrun") => base_flags.extend(["-isysroot".to_string(), mac_sdk(&ws.root)?]),
        Some(path) => base_flags.push(format!("--sysroot={}", folder(path)?)),
    }
    for flag in &spec.flags {
        base_flags.push(folder(flag)?);
    }
    Ok(Toolchain { id, clang, scan_deps, ar, base_flags })
}

fn mac_sdk(cwd: &Path) -> Result<String> {
    let args = ["--sdk", "macosx", "--show-sdk-path"].map(String::from).into();
    let mut env = std::collections::BTreeMap::new();
    env.extend(std::env::var("DEVELOPER_DIR").ok().map(|dir| ("DEVELOPER_DIR".to_string(), dir)));
    let done = run(&Cmd { program: "/usr/bin/xcrun".into(), args, cwd: cwd.into(), env }, cwd)?;
    let path = String::from_utf8_lossy(&done.stdout).trim().to_string();
    if !done.ok || path.is_empty() {
        fail!("xcrun found no macOS SDK: {}", String::from_utf8_lossy(&done.stderr));
    }
    Ok(path)
}

fn check_version(text: &str) -> Result<()> {
    let line = text.lines().next().unwrap_or("");
    let wanted = format!("Robin needs clang {}.{} or newer", OLDEST.0, OLDEST.1);
    let numbers = line.split("clang version ").nth(1).map(|rest| {
        let mut parts = rest.split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().unwrap_or(0));
        (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
    });
    match numbers {
        Some(version) if version >= OLDEST && !line.starts_with("Apple") => Ok(()),
        _ => fail!("`{line}`; {wanted}"),
    }
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error(format!("{} is not valid Unicode", path.display())))
}

fn real(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(crate::manifest::plain(path)),
        Err(e) => fail!("cannot open {}: {e}", path.display()),
    }
}

/// Points `at` to the folder `target`, unless it does already.
fn make_link(at: &Path, target: &Path) -> Result<()> {
    if std::fs::canonicalize(at).is_ok_and(|p| crate::manifest::plain(p) == target) {
        return Ok(());
    }
    let make = || -> std::io::Result<()> {
        std::fs::create_dir_all(at.parent().expect("a link has a folder"))?;
        #[cfg(unix)]
        {
            let aside = at.with_extension(format!("new-{}", std::process::id()));
            let _ = std::fs::remove_file(&aside);
            std::os::unix::fs::symlink(target, &aside)?;
            std::fs::rename(aside, at)
        }
        #[cfg(windows)]
        {
            if junction::exists(at).unwrap_or(false) {
                junction::delete(at)?;
                std::fs::remove_dir(at)?;
            }
            junction::create(target, at)
        }
    };
    make().map_err(|e| Error(format!("cannot link {} to {}: {e}", at.display(), target.display())))
}
