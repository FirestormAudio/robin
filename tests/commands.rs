//! Commands, and what they read.
mod common;
use common::{Space, stderr};

/// `app` includes `gen.h`, which `gen.py` makes from `extra.txt`.
fn space(settings: &str) -> Space {
    let s = Space::small();
    let command = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\"]\noutputs = [\"gen.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + command + settings));
    s.put("extra.txt", "1");
    let lines = [
        "import sys",
        "o = sys.argv[1]",
        "open(o + '/gen.h', 'w').write('#define N ' + open('extra.txt').read() + '\\n')",
        "open(o + '/gen.d', 'w').write('x: extra.txt\\n')",
    ];
    s.put("gen.py", &(lines.join("\n") + "\n"));
    s.edit("app/robin.toml", "deps =", "include_dirs = [\"{gen}\"]\ndeps =");
    s.edit("app/other.cpp", "int other() {\n\treturn 1;", "#include \"gen.h\"\nint other() {\n\treturn N;");
    s
}

fn runs(s: &Space) -> bool {
    s.build(&["debug"]).list().contains(&"command gen".into())
}

#[test]
fn a_script_that_run_names_counts() {
    let s = space("");
    assert!(runs(&s) && !runs(&s));
    s.edit("gen.py", "#define N ", "#define N 1 + ");
    assert!(runs(&s));
}

#[test]
fn a_depfile_added_later_counts() {
    let s = space("inputs = [\"gen.py\"]\n");
    assert!(runs(&s));
    s.edit("robin.toml", "inputs = [\"gen.py\"]", "inputs = [\"gen.py\"]\ndepfile = \"gen.d\"");
    assert!(runs(&s));
    s.put("extra.txt", "2");
    assert!(runs(&s));
}

#[test]
fn check_inputs_finds_what_a_command_does_not_declare() {
    let s = space("inputs = [\"gen.py\"]\n");
    s.build(&["debug"]);
    let out = s.try_build(&["debug", "--check-inputs"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("command `gen`") && said.contains("extra.txt") && said.contains("`inputs`"), "{said}");
    for settings in ["inputs = [\"gen.py\", \"extra.txt\"]\n", "depfile = \"gen.d\"\n"] {
        space(settings).build(&["debug", "--check-inputs"]);
    }
}

#[test]
fn check_inputs_finds_what_a_command_silently_does_without() {
    let s = space("inputs = [\"gen.py\"]\n");
    s.edit("gen.py", "import sys\n", "import os, sys\n");
    s.edit("gen.py", "open('extra.txt').read()", "('1' if os.path.exists('extra.txt') else '2')");
    s.build(&["debug"]);
    let said = stderr(&s.try_build(&["debug", "--check-inputs"]));
    assert!(said.contains("command `gen`") && said.contains("gen.h") && said.contains("`inputs`"), "{said}");
}

/// A command may use the folder of another command, the compiler and so on.
#[test]
fn check_inputs_leaves_what_robin_provides() {
    let s = space("inputs = [\"extra.txt\"]\n");
    let second = "\n[command.second]\nrun = [\"{clang}\", \"-E\", \"-P\", \"{gen}/gen.h\", \"-o\", \"{out}/second.h\"]\noutputs = [\"second.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + second));
    s.edit("app/robin.toml", "\"{gen}\"", "\"{gen}\", \"{second}\"");
    s.build(&["debug", "--check-inputs"]);
}

#[test]
fn keep_going_goes_past_a_failed_command() {
    let s = space("");
    s.put("gen.py", "import sys\nsys.exit('no luck')\n");
    let out = s.try_build(&["debug", "release", "-k"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert_eq!(said.matches("no luck").count(), 1, "{said}");
    assert_eq!(s.outputs().keys().collect::<Vec<_>>(), ["debug/libtext.a", "release/libtext.a"]);
}
