//! C and assembly beside C++.
mod common;
use common::{Space, stderr};

/// The fixture, whose C++ flags reach C++ only, with a library of the files given.
fn space(files: &[(&str, &str)]) -> Space {
    let s = Space::small();
    s.edit(
        "robin.toml",
        "flags = [\"-std=c++23\", \"-Wall\", \"-Werror\"]",
        "flags = [\"-Wall\", \"-Werror\"]\ncxx_flags = [\"-std=c++23\"]\nc_flags = [\"-std=c17\", \"-DONLY_C\"]",
    );
    let names: Vec<String> = files.iter().map(|(name, _)| format!("{name:?}")).collect();
    s.put("low/robin.toml", &format!("[library.low]\nsources = [{}]\ndefines = [\"V=4\"]\n", names.join(", ")));
    files.iter().for_each(|(name, text)| s.put(&format!("low/{name}"), text));
    s
}

const C: &str = "#include \"low.h\"\n#ifndef ONLY_C\n#error c_flags are missing\n#endif\nint class = LOW;\n";

#[test]
fn c_source_gets_no_cxx_flags() {
    let s = space(&[("low.c", C)]);
    s.put("low/low.h", "#define LOW 1\n");
    let out = s.try_build(&["debug:low", "-v"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stderr(&out);
    let compiles: Vec<&str> = said.lines().filter(|l| l.contains(" -c low/low.c ")).collect();
    assert_eq!(compiles.len(), 1, "{said}");
    assert!(compiles[0].contains(" -std=c17 ") && !compiles[0].contains("c++23"), "{}", compiles[0]);
    // And C++ gets none of C's.
    let out = s.try_build(&["debug:app", "-v"]);
    assert!(out.status.success() && !stderr(&out).contains("ONLY_C"), "{}", stderr(&out));
}

#[test]
fn c_header_edit_recompiles_its_users() {
    let s = space(&[("low.c", C), ("other.c", "int other;\n")]);
    s.put("low/low.h", "#define LOW 1\n");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/low.c", "compile low/other.c"]);
    s.put("low/low.h", "#define LOW 2\n");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/low.c"]);
    let again = s.build(&["debug:low"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn capital_s_is_preprocessed_and_small_s_is_not() {
    let s = space(&[
        ("big.S", "#include \"low.h\"\n.data\n.globl big\nbig: .long V, LOW\n"),
        // The preprocessor would turn this into `.set 4, 3`.
        ("small.s", ".set V, 3\n.data\n.globl small\nsmall: .long V\n"),
    ]);
    s.put("low/low.h", "#define LOW 1\n");
    s.build(&["debug:low"]);
    s.put("low/low.h", "#define LOW 2\n");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/big.S"]);
}

#[test]
fn files_the_assembler_reads_count() {
    let s = space(&[
        ("big.S", ".data\n.globl big\nbig: .incbin \"low/table.bin\"\n"),
        ("small.s", ".include \"part.inc\"\n"),
    ]);
    s.edit("low/robin.toml", "defines", "include_dirs = [\"parts\"]\ndefines");
    s.put("low/table.bin", "1");
    s.put("low/parts/part.inc", ".data\n.globl part\npart: .incbin \"low/table.bin\"\n");
    s.build(&["debug:low"]);
    s.put("low/table.bin", "2");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/big.S", "compile low/small.s"]);
    s.edit("low/parts/part.inc", "part:", "part2:\npart:");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/small.s"]);
    s.put("low/small.s", ".macro take file\n.incbin \"\\file\"\n.endm\n");
    let out = s.try_build(&["debug:low"]);
    assert!(!out.status.success() && stderr(&out).contains("low/small.s"), "{}", stderr(&out));
}

#[test]
fn directives_in_capitals_count_too() {
    let s = space(&[("small.s", ".INCLUDE \"low/part.inc\"\n")]);
    s.put("low/part.inc", ".data\npart: .IncBin \"low/table.bin\"\n");
    s.put("low/table.bin", "1");
    s.build(&["debug:low"]);
    s.put("low/table.bin", "2");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/small.s"]);
    s.edit("low/part.inc", "part:", "part2:\npart:");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/small.s"]);
}

#[test]
fn cxx_flags_do_not_split_c_results() {
    let s = space(&[("low.c", C), ("big.S", ".data\n.globl big\nbig: .long V\n")]);
    s.put("low/low.h", "#define LOW 1\n");
    s.build(&["debug"]);
    s.edit("robin.toml", "cxx_flags = [\"-std=c++23\"", "cxx_flags = [\"-std=c++23\", \"-fno-rtti\"");
    let list = s.build(&["debug"]).list();
    assert!(list.iter().any(|r| r == "compile app/app.cpp"), "{list:?}");
    assert!(!list.iter().any(|r| r.contains("low")), "{list:?}");
}

#[test]
fn unknown_kind_of_source_is_an_error() {
    let s = space(&[("low.f90", "")]);
    let out = s.try_build(&["debug:low"]);
    assert!(stderr(&out).contains("low/low.f90") && out.status.code() == Some(1), "{}", stderr(&out));
}

#[test]
fn files_that_inline_assembly_reads_count() {
    let s = space(&[
        (
            "a.cpp",
            "#include \"table.h\"\nasm(\".data\\n\" /* here */ \"a_data: .incbin \\\"low/a.bin\\\"\\n\");\nint a;\n",
        ),
        ("b.c", "__asm__(\".data\\nb_data: .incbin \\\"b.bin\\\"\");\nint b;\n"),
        ("c.cpp", "// asm: .incbin \"low/a.bin\"\nint c;\n"),
    ]);
    s.edit("low/robin.toml", "defines", "include_dirs = [\"parts\"]\ndefines");
    s.put("low/table.h", "asm(R\"(.data\n.incbin \"low/h.bin\"\n)\");\n");
    for file in ["low/a.bin", "low/parts/b.bin", "low/h.bin"] {
        s.put(file, "1");
    }
    s.build(&["debug:low"]);
    for (file, user) in [("low/a.bin", "a.cpp"), ("low/parts/b.bin", "b.c"), ("low/h.bin", "a.cpp")] {
        s.put(file, "2");
        assert_eq!(s.build(&["debug:low"]).list(), ["archive low".to_string(), format!("compile low/{user}")]);
    }
}

#[test]
fn a_file_named_by_a_macro_in_inline_assembly_is_warned_of() {
    let text = "#define FILE \"low/a.bin\"\nasm(\".data\\n.incbin \\\"\" FILE \"\\\"\\n\");\nint a;\n";
    let s = space(&[("a.cpp", text)]);
    s.put("low/a.bin", "1");
    // Every build says so, not only the one that scans.
    for _ in 0..2 {
        let out = s.try_build(&["debug:low"]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(stderr(&out).contains("low/a.cpp") && stderr(&out).contains(".incbin"), "{}", stderr(&out));
    }
}

#[test]
fn what_is_embedded_is_not_read_as_assembly() {
    let s = space(&[
        ("a.cpp", "asm(\".data\\na_data: .incbin \\\"low/manual.txt\\\"\\n\");\nint a;\n"),
        ("b.s", ".data\nb_data: .incbin \"low/manual.txt\"\n"),
    ]);
    s.put("low/manual.txt", "To embed a file:\n.incbin \\name\n");
    let out = s.try_build(&["debug:low"]);
    assert!(out.status.success() && !stderr(&out).contains("manual.txt"), "{}", stderr(&out));
}

#[test]
fn embedded_files_count_however_they_are_named() {
    // A continued line, as an editor on Windows saves it.
    let windows = "asm(\".data\\n\\\r\na_data: .incbin \\\"low/a.bin\\\"\\n\");\r\nint a;\r\n";
    let s = space(&[("a.cpp", windows), ("b.cpp", "asm(\".data\\nb_data: .incbin \\\"b.bin\\\"\\n\");\nint b;\n")]);
    // Clang tells the assembler of its folders in an order of its own.
    s.edit("low/robin.toml", "defines", "flags = [\"-isystemlow/sys\", \"-iquotelow/sys\", \"-Ilow/inc\"]\ndefines");
    for file in ["low/a.bin", "low/sys/b.bin", "low/inc/b.bin"] {
        s.put(file, "1");
    }
    s.build(&["debug:low"]);
    s.put("low/a.bin", "2");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/a.cpp"]);
    s.put("low/inc/b.bin", "2");
    assert_eq!(s.build(&["debug:low"]).list(), ["archive low", "compile low/b.cpp"]);
}

#[test]
fn a_macro_in_a_file_that_inline_assembly_includes_is_warned_of() {
    let s = space(&[("a.cpp", "asm(\".include \\\"low/m.inc\\\"\\n.data\\nembed low/x.bin\\n\");\nint a;\n")]);
    s.put("low/m.inc", ".macro embed name\n.incbin \"\\name\"\n.endm\n");
    s.put("low/x.bin", "1");
    let out = s.try_build(&["debug:low"]);
    assert!(out.status.success() && stderr(&out).contains("low/m.inc: `.incbin"), "{}", stderr(&out));
}

/// Such as one from an archive, or from a computer whose clock is ahead.
#[test]
fn an_embedded_file_from_the_future_does_not_hold_the_build_up() {
    for (name, text) in [
        ("a.cpp", "asm(\".data\\na_data: .incbin \\\"low/x.bin\\\"\\n\");\nint a;\n"),
        ("b.s", ".data\n.incbin \"low/x.bin\"\n"),
    ] {
        let s = space(&[(name, text)]);
        s.put("low/x.bin", "1");
        let file = std::fs::File::options().write(true).open(s.root.join("low/x.bin")).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(86400)).unwrap();
        let mut robin = s.command(&["debug:low"]).stderr(std::process::Stdio::piped()).spawn().unwrap();
        let begun = std::time::Instant::now();
        while robin.try_wait().unwrap().is_none() {
            if begun.elapsed().as_secs() > 60 {
                robin.kill().unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = robin.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{name}: {}", stderr(&out));
        assert!(stderr(&out).contains("keep changing"), "{name}: {}", stderr(&out));
    }
}

/// Some versions of clang leave these files out when they list what a source reads.
#[test]
fn a_change_to_what_embed_reads_recompiles() {
    let s = space(&[("a.cpp", "#include \"data/table.h\"\nstatic_assert(sizeof table == 2);\n")]);
    s.put("low/data/table.h", "constexpr unsigned char table[] = {\n#  embed \"../bin/table.bin\"\n};\n");
    s.put("low/bin/table.bin", "ab");
    s.edit("low/robin.toml", "[library.low]", "[library.low]\nflags = [\"-Wno-error\", \"--embed-dir=low/more\"]");
    s.put("low/b.cpp", "constexpr unsigned char more[] = {\n#embed <more.bin>\n};\nstatic_assert(sizeof more == 3);\n");
    s.put("low/more/more.bin", "abc");
    s.edit("low/robin.toml", "\"a.cpp\"", "\"a.cpp\", \"b.cpp\"");
    s.build(&["debug"]);
    assert!(s.build(&["debug"]).ran.is_empty());
    // As long as before, but not the same.
    s.put("low/bin/table.bin", "xy");
    let compiled = |s: &Space| -> Vec<String> {
        s.build(&["debug"]).list().into_iter().filter(|r| r.starts_with("compile ")).collect()
    };
    assert_eq!(compiled(&s), ["compile low/a.cpp"]);
    s.put("low/more/more.bin", "xyz");
    assert_eq!(compiled(&s), ["compile low/b.cpp"]);
    // The source is what fails, not Robin.
    s.put("low/bin/table.bin", "too long");
    let out = s.try_build(&["debug"]);
    assert!(stderr(&out).contains("static assertion failed"), "{}", stderr(&out));
}
