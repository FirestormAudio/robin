//! `robin why`, which says what made a build do its work again, and `robin list`.
mod common;
use common::{Space, stderr};
use std::process::Output;

fn robin(s: &Space, args: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(args).arg("-C").arg(&s.root).env("ROBIN_CACHE", &s.cache).output().unwrap()
}

/// What `robin why` says of `args`, line by line.
fn why(s: &Space, args: &[&str]) -> Vec<String> {
    let out = robin(s, &[&["why"], args].concat());
    assert!(out.status.success(), "{}", stderr(&out));
    String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect()
}

/// A program of two sources, one of which includes a header, and a command that writes another.
fn space() -> Space {
    let s = Space::small();
    s.put("gen.py", "import sys\nopen(sys.argv[1] + '/made.h', 'w').write('#define MADE 1\\n')\n");
    let more = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\"]\noutputs = [\"made.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + more));
    s.put("x/robin.toml", "[library.x]\nsources = [\"*.cpp\"]\ninclude_dirs = [\"{gen}\"]\n");
    s.put("x/a.cpp", "#include \"a.h\"\n#include <made.h>\nint a() { return A + MADE; }\n");
    s.put("x/b.cpp", "int b() { return 1; }\n");
    s.put("x/a.h", "#define A 1\n");
    s
}

#[test]
fn says_what_changed() {
    let s = space();
    s.build(&["debug:x"]);
    let first = why(&s, &["debug"]);
    assert!(first.contains(&"compile x/a.cpp: it was not built here before".to_string()), "{first:?}");

    s.put("x/a.h", "#define A 2\n");
    s.build(&["debug:x"]);
    let wanted = ["compile x/a.cpp: x/a.h changed", "archive x: x/a.cpp gave another object"];
    assert_eq!(why(&s, &["debug"]), wanted);
    // One that does nothing leaves it as it was.
    s.build(&["debug:x"]);
    assert_eq!(why(&s, &["debug"]), wanted);
    assert_eq!(why(&s, &["debug", "x/a.cpp"]), wanted[..1]);
    assert_eq!(why(&s, &["debug", "x"]), wanted);
    assert_eq!(why(&s, &["debug", "x/b.cpp"]), Vec::<String>::new());

    s.edit("x/robin.toml", "sources", "defines = [\"MORE\"]\nsources");
    s.build(&["debug:x"]);
    let said = why(&s, &["debug", "x/b.cpp"]);
    assert_eq!(said, ["compile x/b.cpp: its flags changed: now also -DMORE"]);
    s.edit("x/robin.toml", "\"MORE\"", "\"LESS\"");
    s.build(&["debug:x"]);
    let said = why(&s, &["debug", "x/b.cpp"]);
    assert_eq!(said, ["compile x/b.cpp: its flags changed: now also -DLESS, no longer -DMORE"]);
}

#[test]
fn knows_commands_and_what_the_cache_gave() {
    let s = space();
    s.build(&["debug:x"]);
    s.edit("gen.py", "MADE 1", "MADE 2");
    s.build(&["debug:x"]);
    let said = why(&s, &["debug"]);
    assert_eq!(said[0], "command gen: gen.py changed");
    assert!(said.contains(&"compile x/b.cpp: a generated folder that its flags name changed".into()), "{said:?}");
    assert!(said.iter().any(|line| line == "compile x/a.cpp: made.h changed"), "{said:?}");
    // The cache has both now, so the next change is one from what was there last, not from what ran last.
    s.edit("gen.py", "MADE 2", "MADE 1");
    s.build(&["debug:x"]);
    s.edit("gen.py", "MADE 1", "MADE 3");
    s.put("x/new.h", "");
    s.build(&["debug:x"]);
    assert_eq!(why(&s, &["debug", "gen"]), ["command gen: gen.py changed"]);
}

#[test]
fn follows_modules_and_links() {
    let s = Space::small();
    if cfg!(windows) || std::env::var_os("ROBIN_TEST_SMALL_STD").is_some() {
        return; // Nothing can be linked.
    }
    s.put(
        "solo/robin.toml",
        "[library.solo]\nsources = [\"*.cpp*\"]\n[executable.main]\nsources = [\"../main.cpp\"]\ndeps = [\"solo\"]\n",
    );
    s.put(
        "solo/solo.cppm",
        "export module solo;\nexport int solo() { return 1; }\nexport inline int two() { return 2; }\n",
    );
    s.put("main.cpp", "import solo;\nint main() { return solo() + two() - 3; }\n");
    s.build(&["debug:main"]);
    // The first changes the library's object, and the second the program's: each compiler puts `two` where it is used.
    s.edit("solo/solo.cppm", "return 1", "return 0");
    s.edit("solo/solo.cppm", "return 2", "return 3");
    s.build(&["debug:main"]);
    let said = why(&s, &["debug", "main"]);
    assert!(said.contains(&"compile main.cpp: module solo changed".to_string()), "{said:?}");
    assert!(said.contains(&"link main: library solo changed, main.cpp gave another object".to_string()), "{said:?}");
}

#[test]
fn mistakes_are_named() {
    let s = space();
    let out = robin(&s, &["why", "nonsense"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("there is no build `nonsense`"), "{}", stderr(&out));
    let out = robin(&s, &["why", "debug"]);
    assert!(out.status.success() && out.stdout.is_empty(), "{}", stderr(&out));
    assert!(stderr(&out).contains("`debug` has not been built here"), "{}", stderr(&out));
}

#[test]
fn lists_builds_and_options() {
    let s = Space::small();
    s.edit("robin.toml", "profile = \"opt\"", "profile = \"opt\"\noptions = { greeting = \"goodbye\" }");
    s.edit("robin.toml", "[option.greeting]", "[option.only]\ndefault = \"\"\n[option.name]\ndefault = \"x y\"\n[option.dirs]\ndefault = [\"a\", \"b\"]\n[option.greeting]");
    s.edit("robin.toml", "greeting = \"goodbye\" }", "greeting = \"goodbye\", dirs = [\"c\", \"d\"] }");
    // It reads no more than the root's robin.toml.
    s.put("broken/robin.toml", "nonsense = 1\n");
    let out = robin(&s, &["list"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let wanted = "\
Builds
  debug     platform host, profile dev
  release   platform host, profile opt, dirs=c;d, greeting=goodbye

Options
  dirs      a list (default: a;b)
  greeting  hello (default), goodbye
  name      any text (default: x y)
  only      any text
";
    assert_eq!(String::from_utf8(out.stdout).unwrap(), wanted);
}

#[test]
fn says_that_a_link_lists_build_is_another() {
    let s = space();
    s.put("list/robin.toml", "[link_list.all]\ndeps = [\"text\"]\n");
    s.build(&["release:all"]);
    let root = s.read("robin.toml").replace("profile.opt", "profile.fast").replace("\"opt\"", "\"fast\"");
    s.put("robin.toml", &root);
    s.build(&["release:all"]);
    let said = why(&s, &["release"]);
    assert!(said.iter().any(|line| line.contains("all") && line.contains("the profile changed")), "{said:?}");
}
