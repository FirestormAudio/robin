//! Every command line that Robin gives Clang's programs. The cache's keys are made from them, so a change to one makes
//! everyone's cache useless, and has to be meant.
#![cfg(unix)]
mod common;
use common::{Space, program, stderr};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const MAC: bool = cfg!(target_os = "macos");

/// An empty workspace, whose toolchain `t` writes down the arguments of each program it runs in `logs`.
fn logged() -> Space {
    let s = Space::empty();
    let (tools, logs) = (s.dir.path().join("llvm"), s.dir.path().join("logs"));
    fs::create_dir_all(tools.join("bin")).unwrap();
    fs::create_dir(&logs).unwrap();
    for tool in ["clang++", "clang-scan-deps", "llvm-ar"] {
        // A response file is gone afterwards. The library's manifest is in another place on every machine, so this
        // clang does not know it, and Robin finds the one below.
        let script = format!(
            "#!/bin/sh\nlog=$(mktemp '{}/{tool}.XXXXXX')\nfor arg; do\n\tprintf '%s\\n' \"$arg\"\n\
             \tcase \"$arg\" in @*) cat \"${{arg#@}}\"; echo;; esac\ndone > \"$log\"\n\
             case \"$*\" in *-print-file-name=*|*-print-library*) exit;; esac\nexec '{}' \"$@\"\n",
            logs.display(),
            program(tool).display()
        );
        let path = tools.join("bin").join(tool);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    if !MAC {
        std::os::unix::fs::symlink(program("ld.lld"), tools.join("bin/ld.lld")).unwrap();
    }
    common::copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/small-std"), &tools.join("lib/c++"));
    let library = if MAC { "libc++" } else { "libstdc++" };
    fs::rename(tools.join("lib/c++/modules.json"), tools.join(format!("lib/c++/{library}.modules.json"))).unwrap();
    s.put(
        "robin.toml",
        &format!(
            r#"
[toolchain.t]
root = "{}"
sysroot = "xcrun"
flags = ["-DTOOLCHAIN"]
std.manifest = "auto"

[platform.p]
toolchain = "t"
flags = ["-DPLATFORM", "-fPIC"]
cxx_flags = ["-std=c++23"]
link_flags = ["-Wl,-S"]

[profile.dev]
flags = ["-g"]

[build.debug]
platform = "p"
profile = "dev"
"#,
            tools.display()
        ),
    );
    s
}

/// What the programs of `s` were told, sorted, without what differs between machines and runs.
fn told(s: &Space) -> Vec<String> {
    let ask = |program: &Path, args: &[&str]| {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let resources = ask(&program("clang++"), &["--no-default-config", "-print-resource-dir"]);
    let resources = fs::canonicalize(resources).unwrap().display().to_string();
    let xcrun = |question: &[&str]| if MAC { ask(Path::new("/usr/bin/xcrun"), question) } else { "none".into() };
    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"]);
    let ld = format!("--ld-path={}", xcrun(&["--find", "ld"]));
    let (real, root) = (fs::canonicalize(&s.root).unwrap().display().to_string(), s.root.display().to_string());
    let clean = |arg: &str| {
        if arg == sdk {
            return "SDK".into();
        }
        if arg == ld {
            return "--ld-path=LD".into();
        }
        if arg.ends_with("/out.a") {
            return "SCRATCH/out.a".into();
        }
        let arg = arg.replace(&resources, "RESOURCES").replace(&real, "ROOT").replace(&root, "ROOT");
        without_hashes(&without_scratch(&arg))
    };
    let mut all = Vec::new();
    for log in common::files(&s.dir.path().join("logs")) {
        let tool = log.file_stem().unwrap().to_str().unwrap().to_string();
        let args = fs::read_to_string(&log).unwrap();
        all.push(std::iter::once(tool).chain(args.lines().map(clean)).collect::<Vec<_>>().join(" "));
    }
    all.sort();
    all
}

/// `arg` with `SCRATCH` for the names under `.robin/tmp` and in the folders there.
fn without_scratch(arg: &str) -> String {
    const TMP: &str = ".robin/tmp/";
    let Some((before, after)) = arg.split_once(TMP) else { return arg.into() };
    let name = after.rsplit('/').next().unwrap();
    let ending = name.split_once('.').map_or(String::new(), |(_, ending)| format!(".{ending}"));
    format!("{before}{TMP}SCRATCH{ending}")
}

/// `arg` with `HASH` for each hash.
fn without_hashes(arg: &str) -> String {
    // The names of folders have only the start of one.
    let is_hash = |part: &&str| [16, 64].contains(&part.len()) && part.chars().all(|c| c.is_ascii_hexdigit());
    let hashes: Vec<&str> = arg.split(|c: char| !c.is_ascii_alphanumeric()).filter(is_hash).collect();
    hashes.iter().fold(arg.to_string(), |arg, hash| arg.replace(hash, "HASH"))
}

#[test]
fn clang_is_told_what_it_always_was() {
    if common::only_clang("its command lines") {
        return;
    }
    let s = logged();
    s.put(
        "low/robin.toml",
        "[library.low]\nsources = [\"low.cppm\", \"low.cpp\", \"c.c\", \"s.s\", \"t.S\"]\n\
         include_dirs = [\"include\"]\nflags = [\"-O1\"]\n",
    );
    s.put("low/include/low.h", "");
    s.put("low/low.cppm", "export module low;\nexport int low();\n");
    s.put("low/low.cpp", "module low;\nint low() { return 0; }\n");
    s.put("low/c.c", "int c;\n");
    s.put("low/s.s", "");
    s.put("low/t.S", "");
    // `-O2` is another way to build `low`, whose BMI is then made by itself.
    s.put(
        "app/robin.toml",
        "[executable.app]\nsources = [\"app.cpp\"]\nflags = [\"-O2\"]\ndeps = [\"low\"]\n\
         link_flags = [\"-L.\"]\nsystem_libs = [\"c\"]\n\
         [plugin.effect]\nsources = [\"effect.cpp\"]\nlink_whole = [\"low\"]\n",
    );
    s.put("app/app.cpp", "import low;\nimport std;\nint main() { return low(); }\n");
    s.put("app/effect.cpp", "int effect;\n");
    s.build(&["debug"]);
    let told = told(&s);

    // Those that every command has, and those of C++ among them.
    let sysroot = if MAC { " -isysroot SDK" } else { "" };
    let all = format!(
        "--no-default-config -resource-dir RESOURCES -Xclang -fmodule-file-home-is-cwd -fdebug-compilation-dir=. \
         -mno-incremental-linker-compatible{sysroot} -DTOOLCHAIN -no-canonical-prefixes -DPLATFORM -fPIC"
    );
    let cxx = format!("{all} -std=c++23 -g");
    let library = if MAC { "libc++" } else { "libstdc++" };
    let mut wanted = vec![
        "clang++ --no-default-config --version".to_string(),
        "clang++ --no-default-config -print-resource-dir".into(),
        format!("clang++ {cxx} -v -fsyntax-only -x c++ /dev/null"),
        format!("clang++ {cxx} -print-library-module-manifest-path"),
        format!("clang++ {cxx} -print-file-name={library}.modules.json"),
    ];
    let low = "-Ilow/include";
    let quiet = "-Wno-unused-command-line-argument";
    let std_quiet = "-Wno-reserved-module-identifier";
    let std = ".robin/tc/t/root/lib/c++/std.cppm";

    let scans = [
        format!("{cxx} -O1 {low} -c low/low.cppm"),
        format!("{cxx} -O2 {low} -c low/low.cppm"),
        format!("{cxx} -O1 {low} -c low/low.cpp"),
        format!("{all} -g -O1 {low} -x c -c low/c.c"),
        format!("{all} -g -O1 {low} {quiet} -x assembler-with-cpp -c low/t.S"),
        format!("{cxx} -O2 -c app/app.cpp"),
        format!("{cxx} -c app/effect.cpp"),
        format!("{cxx} {std_quiet} -c {std}"),
        format!("{cxx} -O2 {std_quiet} -c {std}"),
    ];
    let scanner = "clang-scan-deps -format=p1689 -- .robin/tc/t/root/bin/clang++";
    wanted.extend(scans.map(|args| format!("{scanner} {args} -o x -MD -MT x -MF ROOT/.robin/tmp/SCRATCH.d")));

    let object = "-o .robin/tmp/SCRATCH.o";
    let bmi_too = "-fmodules-reduced-bmi -fmodule-output=.robin/tmp/SCRATCH.pcm";
    let bmi = |name: &str| format!("-fmodule-file={name}=.robin/bmi/HASH.pcm");
    let compiles = [
        // An object alone.
        format!("{cxx} -O1 {low} {} -c low/low.cpp {object}", bmi("low")),
        format!("{all} -g -O1 {low} -x c -c low/c.c {object}"),
        format!("{all} -g -O1 {low} {quiet} -x assembler-with-cpp -c low/t.S {object}"),
        format!("{cxx} -O2 {} {} -c app/app.cpp {object}", bmi("low"), bmi("std")),
        format!("{cxx} -c app/effect.cpp {object}"),
        // An object and a BMI.
        format!("{cxx} -O1 {low} -x c++-module -c low/low.cppm {object} {bmi_too}"),
        format!("{cxx} {std_quiet} -x c++-module -c {std} {object} {bmi_too}"),
        // A BMI alone.
        format!("{cxx} -O2 {low} -x c++-module --precompile-reduced-bmi low/low.cppm -o .robin/tmp/SCRATCH.pcm"),
        format!("{cxx} -O2 {std_quiet} -x c++-module --precompile-reduced-bmi {std} -o .robin/tmp/SCRATCH.pcm"),
    ];
    wanted.extend(compiles.map(|args| format!("clang++ {args} -MD -MT x -MF .robin/tmp/SCRATCH.d")));
    // It lists no files.
    wanted.push(format!("clang++ {all} -g -O1 {low} {quiet} -x assembler -c low/s.s {object}"));

    wanted.push("llvm-ar qcsD out.a low__low.cppm.o low__low.cpp.o low__c.c.o low__s.s.o low__t.S.o".into());

    // What is linked, on Linux, is an archive that only names its objects.
    let linked = if cfg!(target_os = "linux") { ".robin/link/HASH/liblow.a" } else { ".robin/link/HASH.a" };
    if cfg!(target_os = "linux") {
        let names = ["low__low.cppm.o", "low__low.cpp.o", "low__c.c.o", "low__s.s.o", "low__t.S.o"];
        let members: String = names.iter().map(|name| format!(" HASH/{name}")).collect();
        wanted.push(format!("llvm-ar qcsD --thin SCRATCH/out.a{members}"));
    }

    let linker = if MAC { "LD" } else { ".robin/tc/t/root/bin/ld.lld" };
    let shared = if MAC { "-bundle" } else { "-shared" };
    let (object, archive) = (".robin/link/HASH.o", linked);
    let whole = match MAC {
        true => format!("-Wl,-force_load,{archive}"),
        false => format!("-Wl,--whole-archive {archive} -Wl,--no-whole-archive"),
    };
    let list = match MAC {
        true => "-Wl,-dependency_info,.robin/tmp/SCRATCH.d -Wl,-oso_prefix,.",
        false => "-Wl,--dependency-file=.robin/tmp/SCRATCH.d",
    };
    let links = [format!("-Wl,-S -L. {object} {archive} {object} -lc"), format!("{shared} -Wl,-S {object} {whole}")];
    wanted.extend(
        links.map(|args| format!("clang++ {cxx} {quiet} --ld-path={linker} {args} {list} -o .robin/tmp/SCRATCH.out")),
    );

    wanted.sort();
    let without = |all: &[String], other: &[String]| -> String {
        all.iter().filter(|line| !other.contains(line)).map(|line| format!("{line}\n")).collect()
    };
    assert!(told == wanted, "new:\n{}\ngone:\n{}", without(&told, &wanted), without(&wanted, &told));
}

#[test]
fn a_long_archive_goes_through_a_file() {
    if common::only_clang("its command lines") {
        return;
    }
    let s = logged();
    s.put("many/robin.toml", "[library.many]\nsources = [\"*.s\"]\n");
    let names: Vec<String> = (100..240).map(|i| format!("{}{i}.s", "long".repeat(55))).collect();
    names.iter().for_each(|name| s.put(&format!("many/{name}"), ""));
    s.build(&["debug:many"]);
    let told = told(&s);
    let archive: Vec<&String> = told.iter().filter(|line| line.starts_with("llvm-ar")).collect();
    let members: String = names.iter().map(|name| format!(" \"many__{name}.o\"")).collect();
    let wanted = format!("llvm-ar --rsp-quoting=posix @ROOT/.robin/tmp/SCRATCH.rsp \"qcsD\" \"out.a\"{members}");
    assert_eq!(archive, [&wanted]);
}
