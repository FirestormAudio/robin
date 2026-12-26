//! Sources compiled together, in batches.
mod common;
use common::{Space, program, stderr};

const COUNT: usize = 5;

/// The fixture with a library `many`, whose sources `a.cpp` to `e.cpp` go in batches of two.
fn many() -> Space {
    let s = Space::small();
    s.put(
        "many/robin.toml",
        "[library.many]\nunity = 2\nsources = [\"e.cpp\", \"d.cpp\", \"c.cpp\", \"b.cpp\", \"a.cpp\"]\n",
    );
    for name in "abcde".chars() {
        s.put(&format!("many/{name}.cpp"), &format!("#include \"many.h\"\nint {name}() {{ return MANY; }}\n"));
    }
    s.put("many/many.h", "#pragma once\n#define MANY 1\n");
    s
}

/// The sources of each batch, from the generated files the last build's archive was made of.
fn batches(s: &Space) -> Vec<Vec<String>> {
    let mut found: Vec<(String, Vec<String>)> = Vec::new();
    for file in common::files(&s.root.join(".robin/gen")) {
        let text = std::fs::read_to_string(&file).unwrap();
        let sources =
            text.lines().filter_map(|l| Some(l.strip_prefix("#include \"")?.trim_end_matches('"').to_string()));
        found.push((file.file_name().unwrap().to_string_lossy().into_owned(), sources.collect()));
    }
    found.sort();
    found.into_iter().map(|(_, sources)| sources).collect()
}

fn members(s: &Space) -> Vec<String> {
    let archive = s.root.join(".robin/out/debug/libmany.a");
    let out = std::process::Command::new(program(&common::archiver())).arg("t").arg(archive).output().unwrap();
    String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect()
}

fn count(list: &[String], kind: &str) -> usize {
    list.iter().filter(|r| r.starts_with(kind)).count()
}

#[test]
fn batches_follow_the_listed_order() {
    let s = many();
    let list = s.build(&["debug:many"]).list();
    assert_eq!((list.len(), count(&list, "compile ")), (COUNT.div_ceil(2) + 1, COUNT.div_ceil(2)), "{list:?}");
    let expected = [vec!["many/e.cpp", "many/d.cpp"], vec!["many/c.cpp", "many/b.cpp"], vec!["many/a.cpp"]];
    assert_eq!(batches(&s), expected);
    assert_eq!(members(&s), ["many_unity_0.cpp.o", "many_unity_1.cpp.o", "many_unity_2.cpp.o"]);
    let again = s.build(&["debug:many"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn module_units_and_files_with_settings_stay_out() {
    let s = many();
    s.put("many/m.cppm", "export module m;\nexport int m();\n");
    s.put("many/m.cpp", "module m;\nint m() { return 1; }\n");
    s.edit("many/robin.toml", "sources = [", "files.\"d.cpp\".defines = [\"D\"]\nsources = [\"m.cppm\", \"m.cpp\", ");
    s.build(&["debug:many"]);
    assert_eq!(batches(&s), [vec!["many/e.cpp", "many/c.cpp"], vec!["many/b.cpp", "many/a.cpp"]]);
    let expected = ["many__m.cppm.o", "many__m.cpp.o", "many__d.cpp.o", "many_unity_0.cpp.o", "many_unity_1.cpp.o"];
    assert_eq!(members(&s), expected);
}

#[test]
fn batch_that_imports_is_scanned() {
    let s = many();
    s.edit("many/robin.toml", "unity = 2", "unity = 2\ndeps = [\"text\"]");
    s.put("many/b.cpp", "import text;\nint b() { return length(\"four\"); }\n");
    s.build(&["debug:many"]);
    s.edit("text/src/text.cppm", "export int length", "export int width();\nexport int length");
    let list = s.build(&["debug:many"]).list();
    assert_eq!(list.iter().filter(|r| r.starts_with("compile ") && r.contains("many")).count(), 1, "{list:?}");
}

/// GCC cannot read a standard header after an import, which the next source in a batch would have it do.
#[test]
fn with_gcc_sources_that_import_stay_out() {
    let s = many_with_a_module();
    s.put("many/e.cpp", "#include \"many.h\"\n  import held;\nint e() { return held().front(); }\n");
    // This one only looks like it.
    s.put("many/c.cpp", "int imported;\nint c() {\n\timported = 1;\n\treturn imported; // import held;\n}\n");
    s.build(&["debug:many"]);
    let (batched, first) = if common::gcc() {
        (vec![vec!["many/d.cpp", "many/c.cpp"], vec!["many/b.cpp", "many/a.cpp"]], "many__e.cpp.o")
    } else {
        let all = vec![vec!["many/e.cpp", "many/d.cpp"], vec!["many/c.cpp", "many/b.cpp"], vec!["many/a.cpp"]];
        (all, "many_unity_0.cpp.o")
    };
    assert_eq!(batches(&s), batched);
    assert_eq!(members(&s)[..2], ["many__held.cppm.o", first]);
}

/// `many`, with a module whose headers cannot be read again after its import.
fn many_with_a_module() -> Space {
    let s = many();
    s.edit("many/robin.toml", "sources = [", "sources = [\"held.cppm\", ");
    // Only GCC needs a standard header here, and Windows has none for the tests.
    let numbers = match common::gcc() {
        true => "#include <vector>\nusing Numbers = std::vector<int>;\n",
        false => "struct Numbers {\n\tint one;\n\tint front() const { return one; }\n};\n",
    };
    s.put("many/numbers.h", &format!("#pragma once\n{numbers}"));
    s.put(
        "many/held.cppm",
        "module;\n#include \"numbers.h\"\nexport module held;\nexport extern \"C++\" struct Held { int one; };\n\
         export inline Numbers held() { return {1}; }\n",
    );
    s.put("many/d.cpp", "#include \"numbers.h\"\nint d() { return Numbers{1}.front(); }\n");
    s
}

#[test]
fn with_gcc_an_import_is_seen_after_a_mark_or_a_comment() {
    if !common::gcc() {
        return;
    }
    for import in ["\u{feff}import held;", "/* c */ import held;", "/* c\n */ import held;"] {
        let s = many_with_a_module();
        s.put("many/e.cpp", &format!("{import}\nint e() {{ return held().front(); }}\n"));
        s.build(&["debug:many"]);
        assert_eq!(batches(&s), [vec!["many/d.cpp", "many/c.cpp"], vec!["many/b.cpp", "many/a.cpp"]], "{import}");
    }
}

#[test]
fn with_gcc_a_batch_that_imports_by_a_header_gets_a_hint() {
    if !common::gcc() {
        return;
    }
    let s = many_with_a_module();
    s.put("many/held.h", "import held;\n");
    s.put("many/e.cpp", "#include \"held.h\"\nint e() { return held().front(); }\n");
    let said = stderr(&s.try_build(&["debug:many"]));
    assert!(said.contains("include standard headers before") && said.contains("`unity = 0`"), "{said}");
    // What the sources of a batch define themselves is no header's.
    s.put("many/d.cpp", "struct Held { long two; };\n");
    let said = stderr(&s.try_build(&["debug:many"]));
    assert!(said.contains("many/d.cpp:1:8: error: redefinition of"), "{said}");
    assert!(!said.contains("include standard headers"), "{said}");
}

#[test]
fn edit_recompiles_only_its_batch() {
    let s = many();
    s.build(&["debug:many"]);
    s.edit("many/c.cpp", "MANY", "MANY + 1");
    let list = s.build(&["debug:many"]).list();
    assert_eq!((list.len(), count(&list, "compile ")), (2, 1), "{list:?}");
    assert!(list[1].contains("many_unity_1.cpp"), "{list:?}");
    // One added in the middle moves those after it, and leaves the batches before it alone.
    s.put("many/new.cpp", "int added;\n");
    s.edit("many/robin.toml", "\"b.cpp\"", "\"new.cpp\", \"b.cpp\"");
    let list = s.build(&["debug:many"]).list();
    assert_eq!(count(&list, "compile "), 2, "{list:?}");
    assert!(!list.iter().any(|r| r.contains("many_unity_0.cpp")), "{list:?}");
    s.edit("many/many.h", "1", "2");
    assert_eq!(count(&s.build(&["debug:many"]).list(), "compile "), 3);
}

#[test]
fn errors_name_the_real_source() {
    let s = many();
    s.put("many/b.cpp", "int b() {\n\treturn nonsense;\n}\n");
    let said = stderr(&s.try_build(&["debug:many"]));
    assert!(said.contains("many/b.cpp:2:"), "{said}");
    assert!(!said.contains("../"), "{said}");
}

#[test]
fn batches_are_the_same_in_every_checkout() {
    let first = many();
    let mut second = many();
    second.cache = first.cache.clone();
    first.build(&["debug:many"]);
    let report = second.build(&["debug:many"]);
    assert_eq!((report.list(), report.scans), (vec![], 0));
    assert_eq!(first.outputs(), second.outputs());
}

#[test]
fn other_languages_stay_out() {
    let s = many();
    s.edit("robin.toml", "\"-std=c++23\", ", "");
    s.edit("robin.toml", "[profile.dev]", "[profile.dev]\ncxx_flags = [\"-std=c++23\"]");
    s.put("many/low.c", "int low;\n");
    s.edit("many/robin.toml", "\"e.cpp\"", "\"low.c\", \"e.cpp\"");
    s.build(&["debug:many"]);
    assert_eq!(members(&s)[0], "many__low.c.o");
    assert_eq!(batches(&s).len(), 3);
}

#[test]
fn an_import_error_names_the_real_source() {
    let s = many();
    s.put("many/b.cpp", "import text;\nint b() { return length(\"four\"); }\n");
    let said = stderr(&s.try_build(&["debug:many"]));
    assert!(said.contains("many/b.cpp imports `text`") && !said.contains("unity"), "{said}");
    // If only a header has it, any of them may be meant.
    s.put("many/b.cpp", "#include \"text.h\"\nint b() { return 1; }\n");
    s.put("many/text.h", "import nothing;\n");
    let said = stderr(&s.try_build(&["debug:many"]));
    assert!(said.contains("many/c.cpp or many/b.cpp imports `nothing`"), "{said}");
}
