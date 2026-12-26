//! Compiling for another processor, with a standard library that a command puts together.
mod common;
use common::{Space, stderr};

/// Why GCC does not run these.
const WHY: &str = "--target chooses the processor for Clang alone";

const MANIFEST: &str = r#"
[toolchain.board]
root = ["$ROBIN_TEST_LLVM", "/usr"]
links = { library = "library" }
sysroot = "{library}"

[toolchain.board.std]
command = "std"
include_first = "{std}/first.h"
module_unit_defines = ["MODULE_UNIT"]
include_dirs = ["{std}/fixed"]

[tool.python]
find = ["python3", "python"]

[command.std]
run = ["{python}", "make_std.py", "{out}", "{flags}"]
inputs = ["make_std.py"]
outputs = ["std.cppm", "std.compat.cppm", "first.h", "fixed/given.h"]

[platform.board]
toolchain = "board"
flags = ["--target=armv7a-none-eabihf", "-mcpu=cortex-a9", "-Werror"]
cxx_flags = ["-std=c++23"]

[profile.plain]

[build.debug]
platform = "board"
profile = "plain"

[library.low]
sources = ["a.cppm", "a.cpp", "b.cpp", "c.c", "d.S", "e.s"]
"#;

const MAKE_STD: &str = r##"
import os, sys
out, flags = sys.argv[1], sys.argv[2:]
assert "--target=armv7a-none-eabihf" in flags and any(f.startswith("--sysroot=") for f in flags), flags
os.makedirs(out + "/fixed")
def put(name, text):
    with open(out + "/" + name, "w") as file:
        file.write(text)
put("std.cppm", "module;\n#include <given.h>\nexport module std;\nexport namespace std { constexpr int given = GIVEN; }\n")
put("std.compat.cppm", "export module std.compat;\nexport import std;\n")
put("first.h", "#define FIRST 1\n")
put("fixed/given.h", "#define GIVEN 3\n")
"##;

fn space() -> Space {
    let s = Space::empty();
    s.put("robin.toml", MANIFEST);
    s.put("make_std.py", MAKE_STD);
    s.put("library/include/board.h", "#define BOARD 9\n");
    s.put(
        "a.cppm",
        "module;\n#if !MODULE_UNIT || !FIRST\n#error it gets both\n#endif\nexport module a;\nimport std;\n\
         export constexpr int given = std::given;\nexport int a();\n",
    );
    s.put("a.cpp", "module;\n#if !MODULE_UNIT\n#error so does this\n#endif\nmodule a;\nint a() { return given; }\n");
    s.put(
        "b.cpp",
        "#if MODULE_UNIT || !FIRST\n#error it is no part of a module\n#endif\n#include <board.h>\nimport a;\n\
         static_assert(given == 3 && BOARD == 9 && sizeof(void*) == 4);\nint b() { return a(); }\n",
    );
    // Only C++ has something included first.
    s.put("c.c", "#if FIRST || !__arm__\n#error this is C for ARM\n#endif\n#include <board.h>\nint c = BOARD;\n");
    s.put("d.S", "#if FIRST || !__arm__\n#error this is for ARM\n#endif\n.globl d\nd: mov r0, #1\n bx lr\n");
    s.put("e.s", ".globl e\ne: mov r0, #1\n bx lr\n");
    s
}

fn compiled(list: &[String]) -> Vec<&str> {
    list.iter().filter_map(|ran| ran.strip_prefix("compile ")).filter(|source| !source.contains("std")).collect()
}

#[test]
fn everything_is_compiled_for_the_other_processor() {
    if common::only_clang(WHY) {
        return;
    }
    let s = space();
    let list = s.build(&["debug"]).list();
    assert_eq!(compiled(&list), ["a.cpp", "a.cppm", "b.cpp", "c.c", "d.S", "e.s"]);
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

#[test]
fn a_change_to_the_library_reaches_those_who_use_it() {
    if common::only_clang(WHY) {
        return;
    }
    let s = space();
    s.build(&["debug"]);
    s.put("library/include/board.h", "#define BOARD (4 + 5)\n");
    assert_eq!(compiled(&s.build(&["debug"]).list()), ["b.cpp", "c.c"]);
    s.edit("make_std.py", "#define FIRST 1", "#define FIRST 2");
    assert_eq!(compiled(&s.build(&["debug"]).list()), ["a.cpp", "a.cppm", "b.cpp"]);
    s.edit("make_std.py", "#define GIVEN 3", "#define GIVEN 4");
    let out = s.try_build(&["debug"]);
    assert!(!out.status.success() && stderr(&out).contains("static assertion failed"), "{}", stderr(&out));
}

#[test]
fn every_source_gets_the_expected_flags() {
    if common::only_clang(WHY) {
        return;
    }
    space().check_flags("cross", &["debug"]);
}
