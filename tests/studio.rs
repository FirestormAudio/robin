//! A music program for a computer, with most of what Robin can do at the same time: a rule that makes programs and tests
//! of specs, a generated source, unity batches, presets, a module with a partition, a variant, a plugin, C, Rust and a
//! fetched library, built with and without sanitizers. Robin links nothing on Windows.
#![cfg(unix)]
mod common;
#[path = "common/database.rs"]
mod database;
use common::{Space, stderr};
use std::process::Command;

const MANIFEST: &str = r#"rules = ["specs/specs.star"]

[toolchain.host]
root = ["$ROBIN_TEST_LLVM", "/usr"]
sysroot = "xcrun"

[toolchain.host.std]
manifest = "auto"

[platform.host]
toolchain = "host"
flags = ["-fPIC"]
cxx_flags = ["-std=c++23"]
c_flags = ["-std=c17"]

[profile.dev]
speed = ["-Og"]
size = ["-Oz"]

[profile.careful]
sanitize = ["address", "undefined"]
flags = ["-gline-tables-only", "-fno-sanitize-recover=all"]
speed = ["-O1"]
size = ["-O1"]

[profile.fast]
speed = ["-O2"]
size = ["-Oz"]
defines = ["NDEBUG"]
lto = "thin"

[build.debug]
platform = "host"
profile = "dev"

[build.checked]
platform = "host"
profile = "careful"

[build.release]
platform = "host"
profile = "fast"
options = { steps = "8" }

[option.steps]
values = ["4", "8"]
default = "4"

[tool.python]
find = ["python3", "python"]

[preset.strict]
flags = ["-Wall", "-Wextra", "-Werror"]

[preset.code]
use = ["strict"]
unity = 2
when.checked.defines = ["CHECKED"]

[fetch.meter]
git = "METER"
commit = "COMMIT"
manifest = "deps/meter.toml"
"#;

const RULE: &str = r##"
def _specs(ctx):
    names = [path.split("/")[-1].removesuffix("_spec.cpp") for path in ctx.attrs.sources]
    lines = ["#include <cstring>"] + ["bool " + name + "_spec();" for name in names]
    lines.append("int main(int, char** argv) {")
    lines += ["\tif (!std::strcmp(argv[1], \"" + name + "\")) return " + name + "_spec() ? 0 : 1;" for name in names]
    main = ctx.write("main.cpp", "\n".join(lines + ["\treturn 2;", "}", ""]))
    ctx.executable(ctx.name, sources = [main] + ctx.attrs.sources, use = ["strict"], deps = ctx.attrs.deps)
    for name in names:
        ctx.test(name, run = ctx.name, args = [name])

specs = rule(
    implementation = _specs,
    attrs = {"sources": attr.sources(), "deps": attr.targets()},
    must_be_claimed = ["**/*_spec.cpp"],
)
"##;

const FILES: &[(&str, &str)] = &[
    ("robin.toml", MANIFEST),
    ("specs/specs.star", RULE),
    ("deps/meter.toml", "[library.meter]\nsources = [\"*.cpp\"]\npublic.include_dirs = [\".\"]\n"),
    // The engine: a module, sources that are compiled in batches, C, and a table that a script generates.
    (
        "engine/robin.toml",
        r#"[command.wave]
run = ["{python}", "engine/wave.py", "engine/wave.txt", "{steps}", "{out}/wave.cpp"]
inputs = ["wave.txt"]
outputs = ["wave.cpp"]

[library.engine]
use = ["code"]
sources = ["*.cppm", "*.cpp", "clip.c", "{wave}/wave.cpp"]
files."slow.cpp".optimize = "size"
deps = ["meter"]
public.include_dirs = ["include"]

[library.engine_loud]
variant_of = "engine"
defines = ["LOUD"]
"#,
    ),
    ("engine/include/engine.h", "#pragma once\nint gain(int);\nint mix(int, int);\nint pan(int);\nint slow();\n"),
    ("engine/include/clip.h", "#pragma once\n#ifdef __cplusplus\nextern \"C\"\n#endif\nint clip(int);\n"),
    ("engine/note.cppm", "export module engine:note;\nexport constexpr int lowest = 21;\n"),
    ("engine/engine.cppm", "export module engine;\nexport import :note;\nexport int octave(int note);\n"),
    ("engine/engine.cpp", "module engine;\nint octave(int note) { return (note - lowest) / 12; }\n"),
    (
        "engine/gain.cpp",
        "#include \"engine.h\"\n#ifdef LOUD\nint gain(int x) { return x * 4; }\n#else\nint gain(int x) { return x * 2; }\n#endif\n",
    ),
    (
        "engine/mix.cpp",
        "#include \"clip.h\"\n#include \"engine.h\"\n#include <meter.h>\nint mix(int a, int b) { return clip(meter(a) + b); }\n",
    ),
    ("engine/pan.cpp", "#include \"engine.h\"\nint pan(int x) { return x / 2; }\n"),
    ("engine/slow.cpp", "#include \"engine.h\"\nint slow() { return 1; }\n"),
    ("engine/clip.c", "#include \"clip.h\"\nint clip(int x) { return x > 100 ? 100 : x; }\n"),
    ("engine/wave.txt", "3\n"),
    (
        "engine/wave.py",
        "import sys\nstep = int(open(sys.argv[1]).read())\nvalues = [str(step * i) for i in range(int(sys.argv[2]))]\n\
         open(sys.argv[3], 'w').write('extern const int wave[] = {' + ', '.join(values) + '};\\n')\n",
    ),
    // The names of notes, with the standard library's module.
    (
        "names/robin.toml",
        "[library.names]\nuse = [\"strict\"]\nsources = [\"*.cppm\", \"*.cpp\"]\nprivate_deps = [\"engine\"]\n",
    ),
    ("names/names.cppm", "export module names;\nimport std;\nexport std::string name(int note);\n"),
    (
        "names/names.cpp",
        "module names;\nimport engine;\nstd::string name(int note) { return std::format(\"A{}\", octave(note)); }\n",
    ),
    // Presets, in Rust.
    (
        "sounds/Cargo.toml",
        "[package]\nname = \"sounds\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\ncrate-type = [\"staticlib\"]\n\n[workspace]\n",
    ),
    ("sounds/src/lib.rs", "#[unsafe(no_mangle)]\npub extern \"C\" fn sounds() -> i32 {\n    12\n}\n"),
    ("sounds/include/sounds.h", "extern \"C\" int sounds();\n"),
    ("sounds/robin.toml", "[cargo.sounds]\npublic.include_dirs = [\"include\"]\nSYSTEM"),
    // An effect, and a program that loads it.
    (
        "echo/robin.toml",
        "[plugin.echo]\nfile = \"echo.fx\"\nuse = [\"code\"]\nsources = [\"echo.cpp\"]\ndeps = [\"engine\"]\n",
    ),
    ("echo/echo.cpp", "#include <engine.h>\nextern \"C\" int echo(int x) { return gain(x) + 1; }\n"),
    (
        "host/robin.toml",
        "[executable.host]\nsources = [\"host.cpp\"]\n\n[test.loads]\nrun = \"host\"\nargs = [\"{echo}\"]\n",
    ),
    (
        "host/host.cpp",
        "#include <dlfcn.h>\nint main(int, char** argv) {\n\tvoid* effect = dlopen(argv[1], RTLD_NOW);\n\
         \tif (!effect) return 2;\n\tauto* echo = reinterpret_cast<int (*)(int)>(dlsym(effect, \"echo\"));\n\
         \treturn echo && echo(5) == 11 ? 0 : 1;\n}\n",
    ),
    // The second program has the variant, also where `names` uses the engine.
    (
        "specs/robin.toml",
        "[specs.engine_specs]\nsources = [\"engine/*_spec.cpp\"]\ndeps = [\"engine\", \"names\", \"sounds\"]\n\n\
         [specs.loud_specs]\nsources = [\"loud/*_spec.cpp\"]\ndeps = [\"names\", \"engine_loud\"]\n",
    ),
    (
        "specs/engine/mix_spec.cpp",
        "#include <engine.h>\nbool mix_spec() { return mix(3, 4) == 7 && mix(99, 9) == 100; }\n",
    ),
    (
        "specs/engine/gain_spec.cpp",
        "#include <engine.h>\nbool gain_spec() { return gain(3) == 6 && pan(4) + slow() == 3; }\n",
    ),
    ("specs/engine/wave_spec.cpp", "extern const int wave[];\nbool wave_spec() { return wave[3] == 9; }\n"),
    ("specs/engine/names_spec.cpp", "import names;\nimport std;\nbool names_spec() { return name(45) == \"A2\"; }\n"),
    ("specs/engine/sounds_spec.cpp", "#include <sounds.h>\nbool sounds_spec() { return sounds() == 12; }\n"),
    (
        "specs/loud/loud_spec.cpp",
        "#include <engine.h>\nimport engine;\nimport names;\nbool loud_spec() { return gain(3) == 12 && octave(45) == 2; }\n",
    ),
];

/// Nothing, where the tests are not to use the system's standard library, which this needs.
fn space() -> Option<Space> {
    if std::env::var_os("ROBIN_TEST_SMALL_STD").is_some() {
        return None;
    }
    let s = Space::empty();
    let meter = s.dir.path().join("meter.git");
    std::fs::create_dir(&meter).unwrap();
    std::fs::write(meter.join("meter.h"), "#pragma once\nint meter(int);\n").unwrap();
    std::fs::write(meter.join("meter.cpp"), "#include \"meter.h\"\nint meter(int x) { return x; }\n").unwrap();
    let commit = common::commit(&meter);
    for (path, text) in FILES {
        s.put(path, text);
    }
    s.edit("robin.toml", "METER", &meter.display().to_string());
    s.edit("robin.toml", "COMMIT", &commit);
    s.edit("robin.toml", "root = [\"$ROBIN_TEST_LLVM\", \"/usr\"]", &common::toolchain());
    if common::gcc() {
        s.edit("robin.toml", "lto = \"thin\"\n", "");
        s.edit("robin.toml", "-gline-tables-only", "-g1");
    }
    let system = if cfg!(target_os = "linux") { "system_libs = [\"pthread\", \"dl\", \"m\"]\n" } else { "" };
    s.edit("sounds/robin.toml", "SYSTEM", system);
    Some(s)
}

/// Runs the tests of a build, and says which there are and which failed.
fn test(s: &Space, build: &str) -> (Vec<String>, Vec<String>, String) {
    let results = s.dir.path().join("results.xml");
    let _ = std::fs::remove_file(&results);
    let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["test", build, "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache);
    let out = command.arg("--junit").arg(&results).output().unwrap();
    let text = std::fs::read_to_string(&results).unwrap_or_else(|_| panic!("it did not build: {}", stderr(&out)));
    let cases: Vec<&str> = text.split("<testcase ").skip(1).collect();
    let name = |case: &&str| case.split("name=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let mut all: Vec<String> = cases.iter().map(name).collect();
    let mut failed: Vec<String> = cases.iter().filter(|c| c.contains("<failure")).map(name).collect();
    all.sort();
    failed.sort();
    assert_eq!(out.status.success(), failed.is_empty(), "{}", stderr(&out));
    (all, failed, text)
}

/// What a build ran, with short names for what Robin generates.
fn ran(s: &Space, args: &[&str]) -> Vec<String> {
    let short = |text: String| match text.split_once(".robin/gen/") {
        Some((kind, path)) => format!("{kind}{}", path.split_once('/').unwrap().1),
        None => text,
    };
    let mut all: Vec<String> = s.build(args).list().into_iter().map(short).collect();
    all.sort();
    all
}

#[test]
fn everything_works_together() {
    let Some(s) = space() else { return };
    for build in ["debug", "checked"] {
        let (all, failed, said) = test(&s, build);
        assert_eq!(all, ["gain", "loads", "loud", "mix", "names", "sounds", "wave"], "{build}");
        assert_eq!(failed, [""; 0], "{build}: {said}");
    }
    // Links on Linux do not need the libraries themselves, which only the folder of outputs has.
    let libraries = ["archive engine", "archive engine_loud", "archive names"];
    let libraries: Vec<String> =
        libraries.iter().flat_map(|library| [library.to_string(), library.to_string()]).collect();
    let made = if cfg!(target_os = "linux") { libraries } else { vec![] };
    let more = s.build(&["debug", "checked"]);
    assert_eq!((more.list(), more.scans), (made, 0));
    let again = s.build(&["debug", "checked"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));

    // Only the program with the variant has the fault, and only the checked build sees it.
    s.edit("engine/gain.cpp", "return x * 4;", "int y = x + 2147483647; return x * 4 + (y == 5);");
    assert_eq!(test(&s, "debug").1, [""; 0]);
    let (_, failed, said) = test(&s, "checked");
    assert_eq!(failed, ["loud"]);
    assert!(said.contains("engine/gain.cpp:3:") && said.contains("signed integer overflow"), "{said}");
}

#[test]
fn its_build_database_says_enough_to_compile_it() {
    let Some(s) = space() else { return };
    let all = database::Database::of(&s, &["debug"]);
    // The variant has other flags, but its modules are the original's.
    let loud = all.set("engine_loud");
    assert_eq!(loud["family-name"], "engine");
    let units = loud["translation-units"].as_array().unwrap();
    assert!(units.iter().all(|unit| unit["provides"].as_object().unwrap().is_empty()), "{loud:#}");
    if !common::only_clang("Robin builds no modules for editors then") {
        all.compile_all();
    }
}

/// A file, what it has and what it gets instead, the actions that need it, and the tests that fail.
type Edit<'a> = (&'a str, &'a str, &'a str, &'a [&'a [&'a str]], &'a [&'a str]);

#[test]
fn an_edit_reruns_what_it_has_to_and_no_more() {
    let archives = ["archive engine", "archive engine_loud"];
    let links = ["link echo", "link engine_specs", "link loud_specs"];
    let first = ["compile engine_unity_0.cpp", "compile engine_loud_unity_0.cpp"];
    let second = ["compile engine_unity_1.cpp", "compile engine_loud_unity_1.cpp"];
    let edits: &[Edit] = &[
        // Where the result is the same as before, nothing after it runs.
        ("engine/pan.cpp", "x / 2", "x / (1 + 1)", &[&second], &[]),
        ("engine/wave.py", "step * i", "i * step", &[&["command wave"]], &[]),
        (
            "deps/meter.toml",
            "[\"*.cpp\"]",
            "[\"*.cpp\"]\ndefines = [\"X\"]",
            &[&["compile .robin/fetch/meter/meter.cpp"]],
            &[],
        ),
        (
            "engine/include/clip.h",
            "int clip(int);",
            "int clip(int);\nint more(int);",
            &[&first, &["compile engine/clip.c"; 2]],
            &[],
        ),
        // A batch is compiled for both, but only one has other code then.
        (
            "engine/gain.cpp",
            "x * 2",
            "x * 3",
            &[&first, &["archive engine", "link echo", "link engine_specs"]],
            &["gain", "loads"],
        ),
        ("engine/gain.cpp", "x * 4", "x * 5", &[&first, &["archive engine_loud", "link loud_specs"]], &["loud"]),
        ("engine/clip.c", "x > 100 ? 100", "x > 5 ? 5", &[&["compile engine/clip.c"; 2], &archives, &links], &["mix"]),
        // A partition reaches those who import the module, also in another library.
        (
            "engine/note.cppm",
            "21",
            "9",
            &[
                &["bmi engine/engine.cppm", "bmi engine/note.cppm"],
                &["compile engine/engine.cpp"; 2],
                &["compile engine/engine.cppm"; 2],
                &["compile engine/note.cppm"; 2],
                &["compile names/names.cpp", "compile specs/loud/loud_spec.cpp"],
                &archives,
                &links,
            ],
            &["loud", "names"],
        ),
        ("engine/wave.txt", "3", "4", &[&["command wave"], &second, &archives, &links], &["wave"]),
        ("robin.toml", "default = \"4\"", "default = \"8\"", &[&["command wave"], &second, &archives, &links], &[]),
        (
            "names/names.cpp",
            "A{}",
            "B{}",
            &[&["compile names/names.cpp", "archive names", "link engine_specs", "link loud_specs"]],
            &["names"],
        ),
        ("sounds/src/lib.rs", "12", "13", &[&["cargo sounds", "link engine_specs"]], &["sounds"]),
        ("echo/echo.cpp", "+ 1", "+ 2", &[&["compile echo_unity_0.cpp", "link echo"]], &["loads"]),
        (
            "specs/engine/mix_spec.cpp",
            "== 7",
            "== 8",
            &[&["compile specs/engine/mix_spec.cpp", "link engine_specs"]],
            &["mix"],
        ),
        (
            "specs/specs.star",
            "return 2",
            "return 3",
            &[&["compile main.cpp"; 2], &["link engine_specs", "link loud_specs"]],
            &[],
        ),
    ];
    let wrong: String = std::thread::scope(|scope| {
        let running: Vec<_> = edits.chunks(5).map(|edits| scope.spawn(|| try_edits(edits))).collect();
        running.into_iter().map(|part| part.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{wrong}");
}

/// Makes each edit and takes it back, and says what went otherwise than expected.
fn try_edits(edits: &[Edit]) -> String {
    let mut wrong = String::new();
    let Some(s) = space() else { return wrong };
    s.build(&["debug"]);
    assert_eq!(test(&s, "debug").1, [""; 0]);
    for (path, from, to, expected, fail) in edits {
        s.edit(path, from, to);
        let mut expected = expected.concat();
        expected.sort();
        let list = ran(&s, &["debug"]);
        let failed = test(&s, "debug").1;
        if list != expected || failed != *fail {
            wrong += &format!(
                "{path}, {to:?} for {from:?}:\n  ran {list:?}\n  not {expected:?}\n  failed: {failed:?}, not {fail:?}\n"
            );
        }
        // Everything but Cargo's work is still in the cache.
        s.edit(path, to, from);
        let back = ran(&s, &["debug"]);
        if back.iter().any(|ran| ran != "cargo sounds") {
            wrong += &format!("{path}, as it was:\n  ran {back:?}\n");
        }
    }
    wrong
}

/// A spec that is new gets a test, and one that is in no program is an error.
#[test]
fn specs_come_and_go() {
    let Some(s) = space() else { return };
    s.build(&["debug"]);
    s.put("specs/engine/pan_spec.cpp", "#include <engine.h>\nbool pan_spec() { return pan(6) == 3; }\n");
    let expected = ["compile main.cpp", "compile specs/engine/pan_spec.cpp", "link engine_specs"];
    assert_eq!(ran(&s, &["debug"]), expected);
    let (all, failed, _) = test(&s, "debug");
    assert!(all.contains(&"pan".into()) && failed.is_empty(), "{all:?} {failed:?}");
    std::fs::remove_file(s.root.join("specs/engine/pan_spec.cpp")).unwrap();
    assert_eq!(ran(&s, &["debug"]), [""; 0]);
    s.put("specs/lost_spec.cpp", "bool lost_spec() { return true; }\n");
    let out = s.try_build(&["debug"]);
    assert!(!out.status.success() && stderr(&out).contains("specs/lost_spec.cpp"), "{}", stderr(&out));
}

/// Where the system's folders are has other flags on a Mac.
#[cfg(target_os = "linux")]
#[test]
fn every_source_gets_the_expected_flags() {
    if common::only_clang("the expected flags are Clang's") {
        return;
    }
    let Some(s) = space() else { return };
    s.check_flags("studio", &["debug", "release", "checked"]);
}
