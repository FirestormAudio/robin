//! Rules written in Starlark.
mod common;
use common::{Space, stderr};

/// The fixture with `rules/x.star` holding `rule`, and `use_it/robin.toml` holding `toml`.
fn space(rule: &str, toml: &str) -> Space {
    let s = Space::small();
    s.put("robin.toml", &format!("rules = [\"rules/x.star\"]\n{}", s.read("robin.toml")));
    s.put("rules/x.star", rule);
    s.put("use_it/robin.toml", toml);
    s
}

/// A rule that writes a source with one function for each of its `words`.
const TABLE: &str = r#"
def _table(ctx):
    lines = ["import text;"]
    for word in ctx.attrs.words:
        lines.append("int size_of_" + word + "() { return length(\"" + word + "\"); }")
    source = ctx.write("table.cpp", "\n".join(lines) + "\n")
    ctx.library(ctx.name, sources = [source] + ctx.attrs.sources, deps = ctx.attrs.deps)

table = rule(
    implementation = _table,
    attrs = {
        "words": attr.list(),
        "sources": attr.sources(default = []),
        "deps": attr.targets(default = []),
    },
)
"#;

const WORDS: &str = "[table.words]\nwords = [\"one\", \"three\"]\nsources = [\"*.cpp\"]\ndeps = [\"text\"]\n";

fn table() -> Space {
    let s = space(TABLE, WORDS);
    s.put("use_it/more.cpp", "int more() { return 1; }\n");
    s
}

fn fails(s: &Space, args: &[&str]) -> String {
    let out = s.try_build(args);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    stderr(&out)
}

#[test]
fn rule_writes_a_source_that_is_scanned() {
    let s = table();
    let list = s.build(&["debug:words"]).list();
    assert!(list.contains(&"compile use_it/more.cpp".into()), "{list:?}");
    assert_eq!(list.iter().filter(|r| r.starts_with("compile .robin/gen/") && r.ends_with("table.cpp")).count(), 1);
    // The import in it was found, or it would not have compiled.
    assert!(list.iter().any(|r| r.ends_with("text.cppm")), "{list:?}");
    let again = s.build(&["debug:words"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn rules_give_the_same_in_every_checkout() {
    let first = table();
    let mut second = table();
    second.cache = first.cache.clone();
    first.build(&["debug:words"]);
    assert_eq!(second.build(&["debug:words"]).list(), Vec::<String>::new());
    assert_eq!(first.outputs(), second.outputs());
}

#[test]
fn rule_runs_a_command() {
    let rule = r#"
def _made(ctx):
    folder = ctx.run("make", run = ["{clang}", "-E", "-P", "-x", "c++", ctx.attrs.source, "-o", "{out}/made.cpp"],
                     inputs = [ctx.attrs.source], outputs = ["made.cpp"])
    ctx.library(ctx.name, sources = [folder + "/made.cpp"], when = {"release": {"defines": ["X"]}})

made = rule(implementation = _made, attrs = {"source": attr.source()})
"#;
    let s = space(&rule.replace("{clang}", common::compiler_in_braces()), "[made.lib]\nsource = \"in.txt\"\n");
    s.put("use_it/in.txt", "#define NAME made\nint NAME() { return 1; }\n");
    let list = s.build(&["debug:lib"]).list();
    assert!(list.iter().any(|r| r.starts_with("compile ") && r.ends_with("/made.cpp")), "{list:?}");
    s.edit("use_it/in.txt", "return 1", "return 2");
    assert!(s.build(&["debug:lib"]).list().iter().any(|r| r.ends_with("/made.cpp")));
}

#[cfg(unix)]
#[test]
fn rule_makes_one_test_per_source() {
    let rule = r##"
def _checks(ctx):
    names = [path.split("/")[-1].removesuffix("_check.cpp") for path in ctx.attrs.sources]
    text = "#include <cstring>\n"
    text += "".join(["int " + name + "();\n" for name in names])
    text += "int main(int, char** argv) {\n"
    text += "".join(["\tif (!std::strcmp(argv[1], \"" + n + "\")) return " + n + "();\n" for n in names])
    main = ctx.write("main.cpp", text + "\treturn 9;\n}\n")
    ctx.executable(ctx.name, sources = [main] + ctx.attrs.sources)
    for name in names:
        ctx.test(name, run = ctx.name, args = [name], labels = [ctx.name])

checks = rule(implementation = _checks, attrs = {"sources": attr.sources()}, must_be_claimed = ["**/*_check.cpp"])
"##;
    let s = space(rule, "[checks.all]\nsources = [\"*_check.cpp\"]\n");
    s.put("use_it/good_check.cpp", "int good() { return 0; }\n");
    s.put("use_it/bad_check.cpp", "int bad() { return 4; }\n");
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    let out = command.args(["test", "debug", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap();
    let said = stderr(&out);
    assert!(said.contains("test bad failed (exit status: 4)") && said.contains("1 of 2 tests failed: bad"), "{said}");
    // One that no target builds is a mistake.
    s.put("app/lost_check.cpp", "");
    let said = fails(&s, &["debug"]);
    assert!(said.contains("app/lost_check.cpp") && said.contains("`checks`"), "{said}");
}

#[test]
fn unknown_attribute_names_file_and_line() {
    let s = table();
    s.edit("use_it/robin.toml", "sources", "surces");
    let said = fails(&s, &["debug:words"]);
    assert!(said.contains("use_it/robin.toml:3: table `words`: there is no attribute `surces`"), "{said}");
    assert!(said.contains("deps, sources, words"), "{said}");
}

#[test]
fn attributes_are_checked() {
    for (from, to, expected) in [
        ("words = [\"one\", \"three\"]\n", "", "table `words`: it needs `words`"),
        ("[\"one\", \"three\"]", "\"one\"", "robin.toml:2: table `words`: `words` must be a list of strings"),
        ("deps = [\"text\"]", "deps = [\"nothing\"]", "there is no library `nothing`"),
        ("*.cpp", "*.cc", "`*.cc` matches no file"),
        ("[table.words]", "[tabel.words]", "robin.toml:1: there is no rule `tabel`"),
    ] {
        let s = table();
        s.edit("use_it/robin.toml", from, to);
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains(expected), "{expected}: {said}");
    }
}

#[test]
fn a_mistake_in_a_rule_names_its_line() {
    let s = table();
    s.edit("rules/x.star", "ctx.attrs.words:", "ctx.attrs.word:");
    let said = fails(&s, &["debug:words"]);
    assert!(said.contains("rules/x.star:4") && said.contains("table `words`"), "{said}");
    let s = table();
    s.edit("rules/x.star", "deps = ctx", "dps = ctx");
    let said = fails(&s, &["debug:words"]);
    assert!(said.contains("use_it/robin.toml") && said.contains("`dps`"), "{said}");
}

#[test]
fn rule_cannot_open_files() {
    for call in ["open(\"/etc/passwd\")", "read_file(\"robin.toml\")", "glob([\"*\"])", "getenv(\"HOME\")", "time()"] {
        let s = table();
        s.edit("rules/x.star", "    lines = [", &format!("    {call}\n    lines = ["));
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains("not found"), "{said}");
    }
    // It can only write where Robin puts what it generates.
    let s = table();
    s.edit("rules/x.star", "\"table.cpp\"", "\"../../table.cpp\"");
    assert!(fails(&s, &["debug:words"]).contains("../../table.cpp"));
}

#[test]
fn endless_rule_is_stopped() {
    let calls = "    f = lambda f: f(f)\n    f(f)\n";
    let loops = "    for i in range(1000000000):\n        for j in range(1000000000):\n            pass\n";
    for endless in [loops, calls] {
        let s = table();
        s.edit("rules/x.star", "    lines = [", &format!("{endless}    lines = ["));
        let begun = std::time::Instant::now();
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains("table `words`"), "{said}");
        assert!(begun.elapsed() < std::time::Duration::from_secs(30), "{:?}", begun.elapsed());
    }
}

#[test]
fn rules_load_from_other_files() {
    let s = table();
    let text = s.read("rules/x.star");
    s.put("rules/lib/impl.star", &text.replace("table = rule(", "made_table = rule("));
    s.put("rules/x.star", "load(\"lib/impl.star\", \"made_table\")\ntable = made_table\n");
    s.build(&["debug:words"]);
}

#[test]
fn load_cycle_is_an_error() {
    let s = table();
    s.put("rules/x.star", "load(\"y.star\", \"y\")\nx = 1\n");
    s.put("rules/y.star", "load(\"x.star\", \"x\")\ny = 1\n");
    let said = fails(&s, &["debug:words"]);
    assert!(said.contains("rules/x.star -> rules/y.star -> rules/x.star"), "{said}");
    s.put("rules/y.star", "load(\"../../outside.star\", \"x\")\ny = 1\n");
    assert!(fails(&s, &["debug:words"]).contains("outside"));
}

#[test]
fn editing_a_rule_rebuilds_only_its_outputs() {
    let s = table();
    s.build(&["debug"]);
    s.edit("rules/x.star", "    lines = [", "    # Nothing else.\n    lines = [");
    assert_eq!(s.build(&["debug"]).list(), Vec::<String>::new());
    s.edit("rules/x.star", "size_of_", "length_of_");
    let list = s.build(&["debug"]).list();
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(list[0] == "archive words" && list[1].ends_with("table.cpp"), "{list:?}");
}

#[test]
fn a_rule_can_use_an_options_values() {
    let rule = r#"
def _each(ctx):
    option = ctx.attrs.option
    when = {option.name: {v: {"defines": ["CHOSEN_" + v]} for v in option.values}}
    ctx.library(ctx.name, sources = ctx.attrs.sources, when = when)

each = rule(implementation = _each, attrs = {"option": attr.option(), "sources": attr.sources()})
"#;
    let s = space(rule, "[each.lib]\noption = \"greeting\"\nsources = [\"a.cpp\"]\n");
    s.put("use_it/a.cpp", "#ifndef CHOSEN_goodbye\n#error wrong\n#endif\n");
    s.build(&["debug:lib", "--option", "greeting=goodbye"]);
    assert!(!s.try_build(&["debug:lib"]).status.success());
    s.edit("robin.toml", "[option.greeting]", "[option.only]\ndefault = \"\"\n[option.greeting]");
    s.edit("use_it/robin.toml", "\"greeting\"", "\"only\"");
    let out = s.try_build(&["debug:lib"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("each `lib`") && said.contains("option `only` has no list of `values`"), "{said}");
}

#[test]
fn an_unused_file_that_a_rule_claims_is_an_error() {
    let rule = r#"
def _checks(ctx):
    ctx.library(ctx.name, sources = ctx.attrs.sources)

checks = rule(implementation = _checks, attrs = {"sources": attr.sources()}, must_be_claimed = ["**/*_check.cpp"])
"#;
    let s = space(rule, "[checks.lib]\nsources = [\"a_check.cpp\"]\n");
    s.put("use_it/a_check.cpp", "int a;\n");
    s.build(&["debug:lib"]);
    s.put("elsewhere/b_check.cpp", "int b;\n");
    let said = fails(&s, &["debug:lib"]);
    assert!(said.contains("elsewhere/b_check.cpp") && said.contains("`checks`"), "{said}");
    // Any target will do, even one that has it only in some builds.
    s.put("elsewhere/robin.toml", "[library.other]\nwhen.debug.sources = [\"b_check.cpp\"]\n");
    s.build(&["debug:lib"]);
}

#[test]
fn a_rule_file_from_outside_is_refused() {
    let s = table();
    let outside = s.dir.path().join("outside.star");
    std::fs::write(&outside, "SECRET = \"x\"\n").unwrap();
    let outside = outside.to_str().unwrap().replace('\\', "/");
    let text = s.read("rules/x.star");
    for path in [outside.as_str(), "{root}/x.star"] {
        s.put("rules/x.star", &format!("load(\"{path}\", \"SECRET\")\n{text}"));
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains("is outside the workspace"), "{said}");
        s.put("rules/x.star", &text);
        s.edit("robin.toml", "rules = [\"rules/x.star\"]", &format!("rules = [\"{path}\"]"));
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains("is outside the workspace"), "{said}");
        s.edit("robin.toml", &format!("rules = [\"{path}\"]"), "rules = [\"rules/x.star\"]");
    }
}

/// These fail at their first allocation, so they never use the memory they ask for.
#[test]
fn a_rule_cannot_ask_for_all_memory() {
    // The second is worked out as the file is loaded.
    for (greedy, place) in [("ctx.name * 400000000", "table `words`"), ("\"x\" * 2000000000", "rules/x.star")] {
        let s = table();
        s.edit("rules/x.star", "    lines = [", &format!("    big = {greedy}\n    lines = ["));
        let said = fails(&s, &["debug:words"]);
        assert!(said.contains(place) && said.contains("memory"), "{said}");
    }
}

#[test]
fn a_limit_hit_in_a_file_names_the_file() {
    let s = table();
    s.put("rules/x.star", &format!("x = [i for i in range(1000000000) if i < 0]\n{TABLE}"));
    let said = fails(&s, &["debug:words"]);
    assert!(said.contains("rules/x.star"), "{said}");
}

#[test]
fn a_wrong_when_of_a_rule_names_no_line() {
    let rule = "def _r(ctx):\n    ctx.library(ctx.name, when = {\"nowhere\": {\"defines\": [\"X\"]}})\n\nr = rule(implementation = _r, attrs = {})\n";
    let said = fails(&space(rule, "\n\n[r.it]\n"), &["debug"]);
    // Its settings are in no file that has lines.
    assert!(said.contains("use_it/robin.toml (r `it`): library `it`: when.nowhere"), "{said}");
}

#[test]
fn files_that_generated_assembly_reads_count() {
    let rule = r#"
def _r(ctx):
    text = 'asm(".data\\nit_data: .incbin \\"use_it/x.bin\\"\\n");\nint it;\n'
    ctx.library(ctx.name, sources = [ctx.write("it.cpp", text)])

r = rule(implementation = _r, attrs = {})
"#;
    let s = space(rule, "[r.it]\n");
    s.put("use_it/x.bin", "1");
    s.build(&["debug:it"]);
    s.put("use_it/x.bin", "2");
    assert_eq!(s.build(&["debug:it"]).list().len(), 2);
}

#[test]
fn a_rule_can_make_a_library_of_what_a_script_generates() {
    let rule = r#"
def _strings(ctx):
    names = [path.split("/")[-1].removesuffix(".txt") for path in ctx.attrs.languages]
    made = []
    for name, path in zip(names, ctx.attrs.languages):
        folder = ctx.run(ctx.name + "_" + name, run = ["{python}", ctx.attrs.script, path, "{out}/" + name + ".cpp"],
                         inputs = [ctx.attrs.script, path], outputs = [name + ".cpp"])
        made.append(folder + "/" + name + ".cpp")
    ctx.library(ctx.name, sources = made + ctx.attrs.sources, public = {"include_dirs": [ctx.folder]})

strings = rule(
    implementation = _strings,
    attrs = {"languages": attr.sources(), "script": attr.source(), "sources": attr.sources()},
)
"#;
    let s = space(rule, "[strings.words]\nlanguages = [\"*.txt\"]\nscript = \"make.py\"\nsources = [\"use.cpp\"]\n");
    s.put("robin.toml", &format!("{}\n[tool.python]\nfind = [\"python\", \"python3\"]\n", s.read("robin.toml")));
    s.put("use_it/make.py", "import sys\nname = open(sys.argv[1]).read().strip()\nopen(sys.argv[2], \"w\").write('#include \"words.h\"\\nint ' + name + '() { return 1; }\\n')\n");
    s.put("use_it/words.h", "int english();\nint german();\n");
    s.put("use_it/use.cpp", "#include \"words.h\"\nint words() { return english() + german(); }\n");
    s.put("use_it/en.txt", "english\n");
    s.put("use_it/de.txt", "german\n");
    let list = s.build(&["debug:words"]).list();
    let count = |list: &[String], kind: &str| list.iter().filter(|r| r.starts_with(kind)).count();
    assert_eq!((count(&list, "command "), count(&list, "compile ")), (2, 3), "{list:?}");
    s.put("use_it/de.txt", "deutsch\n");
    s.edit("use_it/words.h", "german", "deutsch");
    s.edit("use_it/use.cpp", "german", "deutsch");
    assert_eq!(count(&s.build(&["debug:words"]).list(), "command "), 1);
}

#[cfg(unix)]
#[test]
fn a_rule_can_make_a_test_of_a_tool_that_keeps_what_it_prints() {
    let rule = "def _said(ctx):\n    ctx.test(ctx.name, run = \"shell\", args = [\"-c\", \"echo \" + ctx.attrs.text], output = ctx.name + \".txt\")\nsaid = rule(implementation = _said, attrs = {\"text\": attr.text()})\n";
    let s = space(rule, "[said.greeting]\ntext = \"hello\"\n");
    s.put("robin.toml", &format!("{}\n[tool.shell]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    let out = command.args(["test", "-C"]).arg(&s.root).arg("debug").env("ROBIN_CACHE", &s.cache).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(s.read(".robin/out/debug/greeting.txt"), "hello\n");
}

#[cfg(unix)]
#[test]
fn a_rule_can_make_a_product() {
    let rule = "def _packed(ctx):\n    script = ctx.write(\"pack.sh\", \"cp $1 $2/packed\")\n    ctx.executable(ctx.name + \"_program\", sources = ctx.attrs.sources)\n    ctx.product(ctx.name, run = [\"{shell}\", script, \"{\" + ctx.name + \"_program}\", \"{out}\"], outputs = [\"packed\"])\npacked = rule(implementation = _packed, attrs = {\"sources\": attr.sources()})\n";
    let s = space(rule, "[packed.all]\nsources = [\"main.cpp\"]\n");
    s.put("use_it/main.cpp", "int main() { return 0; }\n");
    s.put("robin.toml", &format!("{}\n[tool.shell]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    let list = s.build(&["debug:all"]).list();
    assert!(list.contains(&"product all".to_string()), "{list:?}");
    let out = s.root.join(".robin/out/debug");
    assert_eq!(std::fs::read(out.join("packed")).unwrap(), std::fs::read(out.join("all_program")).unwrap());
}

#[test]
fn an_excluded_file_is_not_claimed() {
    let rule = r#"
def _checks(ctx):
    ctx.library(ctx.name, sources = ctx.attrs.sources)

checks = rule(implementation = _checks, attrs = {"sources": attr.sources()}, must_be_claimed = ["**/*_check.cpp"])
"#;
    let s = space(rule, "[checks.lib]\nsources = [\"a_check.cpp\"]\n");
    s.put("use_it/a_check.cpp", "int a;\n");
    s.put("elsewhere/b_check.cpp", "int b;\n");
    s.put("elsewhere/c.cpp", "int c;\n");
    let root = s.read("robin.toml");
    s.put("elsewhere/robin.toml", "[library.other]\nsources = [\"*.cpp\"]\nexclude = [\"b_check.cpp\"]\n");
    let said = fails(&s, &["debug:lib"]);
    assert!(said.contains("elsewhere/b_check.cpp") && said.contains("`checks`"), "{said}");
    // Nor if it is a preset's preset that excludes it.
    let presets = "[preset.less]\nexclude = [\"elsewhere/b_check.cpp\"]\n[preset.more]\nuse = [\"less\"]\n";
    s.put("robin.toml", &format!("{root}\n{presets}"));
    s.put("elsewhere/robin.toml", "[library.other]\nuse = [\"more\"]\nsources = [\"*.cpp\"]\n");
    let said = fails(&s, &["debug:lib"]);
    assert!(said.contains("elsewhere/b_check.cpp") && said.contains("`checks`"), "{said}");
}
