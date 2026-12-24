//! Libraries compiled again with other flags. Robin only cross-compiles on Windows, so there is nothing to run there.
#![cfg(unix)]
mod common;
use common::{Space, stderr};
use std::process::Command;

/// `math` is a module of two units with a variant `math_fast`; `user` uses it, and `plain` and `fast` use both.
fn space() -> Space {
    let s = Space::small();
    s.put("math/robin.toml", "[library.math]\nsources = [\"*.cppm\", \"*.cpp\"]\npublic.include_dirs = [\"include\"]\n\n[library.math_fast]\nvariant_of = \"math\"\nflags = [\"-DFAST=1\"]\n");
    s.put("math/include/math_name.h", "#define NAME \"math\"\n");
    s.put("math/math.cppm", "export module math;\n#ifdef FAST\nint base() { return 10; }\n#else\nint base() { return 0; }\n#endif\nexport int inner();\nexport int outer() { return base() + inner(); }\n");
    s.put("math/inner.cpp", "module math;\n#ifdef FAST\nint inner() { return base() / 10 + 1; }\n#else\nint inner() { return 1; }\n#endif\n");
    s.put("user/robin.toml", "[library.user]\nsources = [\"user.cpp\"]\ndeps = [\"math\"]\n");
    s.put("user/user.cpp", "import math;\nint user() { return inner() * 100; }\n");
    let main = "#include <cstdio>\n#include \"math_name.h\"\nimport math;\nint user();\nint main() { std::printf(NAME \" %d %d\\n\", inner(), user()); }\n";
    for (program, math) in [("plain", "math"), ("fast", "math_fast")] {
        s.put(
            &format!("{program}/robin.toml"),
            &format!("[executable.{program}]\nsources = [\"main.cpp\"]\ndeps = [\"user\", \"{math}\"]\n"),
        );
        s.put(&format!("{program}/main.cpp"), main);
    }
    s
}

fn run(s: &Space, program: &str) -> String {
    let out = Command::new(s.root.join(".robin/out/debug").join(program)).output().unwrap();
    assert!(out.status.success(), "{program}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap()
}

fn error(s: &Space, code: i32) -> String {
    let out = s.try_build(&["debug"]);
    assert_eq!(out.status.code(), Some(code), "{}", stderr(&out));
    stderr(&out)
}

#[test]
fn a_variant_replaces_the_original_in_the_whole_program() {
    let s = space();
    s.build(&["debug:fast"]);
    // `user` lists the original, and gets the variant too.
    assert_eq!(run(&s, "fast"), "math 2 200\n");
}

#[test]
fn a_file_that_a_variant_includes_reaches_its_own_modules() {
    let s = space();
    s.put("math/fast.h", "#define FAST 1\n");
    s.edit("math/robin.toml", "\"-DFAST=1\"", "\"-include\", \"math/fast.h\"");
    // The compiler puts this into whoever imports it.
    s.edit("math/math.cppm", "#ifdef FAST\n", "#ifdef FAST\nconstexpr int one = 1;\n");
    s.edit("math/math.cppm", "#else\n", "#else\nconstexpr int one = 7;\n");
    s.edit("math/inner.cpp", "base() / 10 + 1", "base() / 10 + one");
    s.build(&["debug"]);
    assert_eq!((run(&s, "plain"), run(&s, "fast")), ("math 1 100\n".into(), "math 2 200\n".into()));
}

/// The batches of both have the same names and sources, so nothing but the flags tells them apart.
#[test]
fn a_variant_has_batches_of_its_own() {
    let s = space();
    s.edit("math/robin.toml", "public.", "unity = 2\npublic.");
    s.put("math/fast.h", "#define FAST 1\n");
    s.edit("math/robin.toml", "\"-DFAST=1\"", "\"-include\", \"math/fast.h\"");
    for name in ["one", "two", "three"] {
        s.put(
            &format!("math/{name}.cpp"),
            &format!("#ifdef FAST\nint {name}() {{ return 2; }}\n#else\nint {name}() {{ return 1; }}\n#endif\n"),
        );
    }
    let sum = "int one();\nint two();\nint three();\nint main() { return one() + two() + three(); }\n";
    let status = |program: &str| Command::new(s.root.join(".robin/out/debug").join(program)).status().unwrap().code();
    for program in ["plain", "fast"] {
        s.put(&format!("{program}/main.cpp"), sum);
    }
    let list = s.build(&["debug"]).list();
    // Two of the three sources, and the third.
    assert_eq!(list.iter().filter(|ran| ran.contains("_unity_")).count(), 4, "{list:?}");
    assert_eq!((status("plain"), status("fast")), (Some(3), Some(6)));
    s.edit("math/three.cpp", "return 2", "return 3");
    s.build(&["debug"]);
    assert_eq!((status("plain"), status("fast")), (Some(3), Some(7)));
}

#[test]
fn other_programs_keep_the_original() {
    let s = space();
    s.build(&["debug"]);
    assert_eq!((run(&s, "plain"), run(&s, "fast")), ("math 1 100\n".into(), "math 2 200\n".into()));
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn a_dependency_can_bring_the_variant() {
    let s = space();
    s.edit("user/robin.toml", "\"math\"", "\"math_fast\"");
    s.edit("plain/robin.toml", "\"user\", \"math\"", "\"user\"");
    // It lists neither, but may import only from what it lists.
    s.put("plain/main.cpp", "#include <cstdio>\nint user();\nint main() { std::printf(\"%d\\n\", user()); }\n");
    s.build(&["debug:plain"]);
    assert_eq!(run(&s, "plain"), "200\n");
}

#[test]
fn listing_both_is_an_error() {
    let s = space();
    s.edit("fast/robin.toml", "\"math_fast\"", "\"math_fast\", \"math\"");
    let said = error(&s, 2);
    assert!(
        said.contains("fast/robin.toml") && said.contains("lists both `math` and its variant `math_fast`"),
        "{said}"
    );
}

#[test]
fn two_variants_of_one_library_are_an_error() {
    let s = space();
    s.put("other/robin.toml", "[library.math_slow]\nvariant_of = \"math\"\nflags = [\"-O0\"]\n");
    s.edit("user/robin.toml", "\"math\"", "\"math_slow\"");
    let said = error(&s, 2);
    assert!(said.contains("`fast`") && said.contains("`math_fast`") && said.contains("`math_slow`"), "{said}");
}

#[test]
fn a_variant_cannot_change_sources_or_public_settings() {
    for (line, key) in [
        ("sources = [\"inner.cpp\"]", "sources"),
        ("public.defines = [\"X\"]", "public"),
        ("deps = [\"text\"]", "deps"),
        ("when.debug.unity = 4", "unity"),
        ("files.\"inner.cpp\".flags = [\"-O1\"]", "files"),
    ] {
        let s = space();
        s.edit("math/robin.toml", "flags = [\"-DFAST=1\"]", line);
        let said = error(&s, 2);
        assert!(said.contains("`math_fast`") && said.contains(&format!("`{key}`")), "{line}: {said}");
    }
}

#[test]
fn a_variant_of_a_variant_is_an_error() {
    let s = space();
    s.put("other/robin.toml", "[library.more]\nvariant_of = \"math_fast\"\n");
    assert!(error(&s, 2).contains("`math_fast` is a variant itself"));
    s.put("other/robin.toml", "[library.more]\nvariant_of = \"plain\"\n");
    assert!(error(&s, 2).contains("there is no library `plain`"));
}

#[test]
fn defines_and_intent_can_differ() {
    let s = space();
    s.edit("math/robin.toml", "flags = [\"-DFAST=1\"]", "when.debug.defines = [\"FAST\"]\noptimize = \"size\"");
    s.edit("robin.toml", "speed = [\"-Og\"]", "speed = [\"-Og\"]\nsize = [\"-Oz\"]");
    s.build(&["debug:fast"]);
    assert_eq!(run(&s, "fast"), "math 2 200\n");
}

/// The linker takes from an archive only what those before it miss.
#[test]
fn the_variant_is_linked_where_the_original_would_be() {
    let s = space();
    // By name, `a_user` comes before the variant, and nothing ties the two.
    s.put("a/robin.toml", "[library.a_user]\nsources = [\"a.cpp\"]\nlink_deps = [\"math\"]\n");
    s.put("a/a.cpp", "extern \"C\" int extra();\nint user() { return extra(); }\n");
    s.put("math/extra.cpp", "extern \"C\" int extra() { return 7; }\n");
    s.put("fast/main.cpp", "int user();\nint main() { return user() - 7; }\n");
    for deps in ["\"math_fast\", \"a_user\"", "\"a_user\", \"math_fast\""] {
        s.put("fast/robin.toml", &format!("[executable.fast]\nsources = [\"main.cpp\"]\ndeps = [{deps}]\n"));
        s.build(&["debug:fast"]);
        run(&s, "fast");
    }
}

#[test]
fn only_a_library_can_be_a_variant() {
    let s = space();
    s.put("other/robin.toml", "[executable.odd]\nvariant_of = \"math\"\n");
    assert!(error(&s, 2).contains("executable `odd`: `variant_of` is for libraries"), "{}", error(&s, 2));
    let s = space();
    for preset in ["variant_of = \"math\"", "when.debug.variant_of = \"math\""] {
        let s = space();
        s.put("robin.toml", &format!("{}\n[preset.odd]\n{preset}\n", s.read("robin.toml")));
        assert!(error(&s, 2).contains("preset `odd`: `variant_of` is for libraries"), "{preset}: {}", error(&s, 2));
    }
    s.build(&["debug:math"]);
}
