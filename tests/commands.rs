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

#[test]
fn a_file_of_arguments_counts() {
    let s = space("");
    s.edit("robin.toml", "\"{out}\"]\noutputs", "\"{out}\", \"@args.txt\"]\noutputs");
    s.put("args.txt", "1");
    assert!(runs(&s) && !runs(&s));
    s.put("args.txt", "2");
    assert!(runs(&s));
}

/// Such as a cache of its own. Its contents are no reason to run again.
#[test]
fn a_file_that_the_command_updates_is_no_input() {
    let s = space("");
    s.edit("robin.toml", "\"{out}\"]\noutputs", "\"{out}\", \"--cache=state.db\"]\noutputs");
    s.edit("gen.py", "o = sys.argv[1]\n", "o = sys.argv[1]\nopen('state.db', 'a').write('x')\n");
    s.put("state.db", "x");
    assert!(runs(&s));
    assert!(!runs(&s));
    s.edit("gen.py", "#define N ", "#define N 1 + ");
    assert!(runs(&s));
    assert!(!runs(&s));
}

#[test]
fn check_inputs_never_writes_outside_its_folder() {
    let s = space("inputs = [\"gen.py\"]\ndepfile = \"gen.d\"\n");
    let far = "x/../../../../../shared.txt";
    s.edit("gen.py", "x: extra.txt", &format!("x: extra.txt {far}"));
    let shared = s.dir.path().join("shared.txt");
    for depth in ["", "a/", "a/b/", "a/b/c/"] {
        s.put(&format!("{depth}shared.txt"), "inside");
    }
    std::fs::write(&shared, "outside").unwrap();
    s.edit("gen.py", far, "../shared.txt");
    let out = s.try_build(&["debug", "--check-inputs"]);
    assert!(stderr(&out).contains("../shared.txt") && stderr(&out).contains("outside"), "{}", stderr(&out));
    assert_eq!(s.read("shared.txt"), "inside");
    assert_eq!(std::fs::read_to_string(shared).unwrap(), "outside");
}

#[test]
fn check_inputs_runs_as_deep_as_a_build() {
    let s = space("inputs = [\"gen.py\", \"extra.txt\"]\n");
    let line = "import os\nopen(o + '/gen.h', 'a').write('// ' + os.path.relpath('extra.txt', o).replace(os.sep, '/') + '\\n')\n";
    s.put("gen.py", &(s.read("gen.py") + line));
    s.build(&["debug", "--check-inputs"]);
}

#[test]
fn check_inputs_hides_the_workspace_around() {
    let s = space("inputs = [\"gen.py\", \"extra.txt\"]\n");
    let lines = "import os\nd = os.getcwd()\nwhile not os.path.exists(d + '/robin.toml'):\n\tassert d != os.path.dirname(d)\n\td = os.path.dirname(d)\n";
    s.put("gen.py", &(s.read("gen.py") + lines));
    s.build(&["debug"]);
    assert_eq!(s.try_build(&["debug", "--check-inputs"]).status.code(), Some(1));
}
