//! A small firmware, with all that one asks of a build at the same time: code that runs from slow memory, which a file
//! lists, link-time optimization for the rest, ARM code among Thumb code, assembly, a module, a generated source, options
//! and a linker script, linked by another program from a link list.
mod common;
use common::Space;
use std::collections::BTreeMap;
use std::process::Command;

/// Why GCC does not run these.
const WHY: &str = "--target, -flto=thin and lld are Clang's";

const MANIFEST: &str = r#"
[toolchain.board]
root = ["$ROBIN_TEST_LLVM", "/usr"]

[tool.python]
find = ["python3", "python"]

[option.checked]
default = ["core"]

[option.limit]
default = "7"

[platform.board]
toolchain = "board"
flags = ["--target=armv7a-none-eabihf", "-mcpu=cortex-a9", "-mthumb", "-ffreestanding", "-Werror"]
cxx_flags = ["-std=c++23", "-fno-exceptions", "-fno-rtti"]
link_flags = ["--target=armv7a-none-eabihf", "-nostdlib", "-static", "-fuse-ld=lld", "-Wl,-T,board.ld"]

[profile.optimized]
flags = ["-g"]
speed = ["-O2"]
size = ["-Oz"]

[build.release]
platform = "board"
profile = "optimized"

[command.table]
run = ["{python}", "make_table.py", "{out}/table.cpp", "{limit}"]
inputs = ["make_table.py"]
outputs = ["table.cpp"]

[library.app]
sources = ["src/**/*.cpp", "src/**/*.cppm", "src/start.S", "{table}/table.cpp"]
exclude = ["@slow.txt"]
flags = ["-flto=thin"]
deps = ["slow"]
files."src/start.S".flags = ["-fno-lto"]
files."src/dsp/*.cpp".flags = ["-marm"]
files."src/{checked}/*.cpp".defines = ["CHECKED"]

[library.slow]
sources = ["@slow.txt"]
optimize = "size"

[link_list.image]
deps = ["app"]
"#;

const SCRIPT: &str = "ENTRY(start)
SECTIONS {
  .slow 0x0c000000 : { *libslow.a:*(.text* .rodata*) }
  .fast 0x20020000 : { *(.start) *(.text* .rodata*) }
  .ARM.exidx : { *(.ARM.exidx*) }
  .data : { *(.data* .bss*) }
}
";

fn space() -> Space {
    let s = Space::empty();
    s.put("robin.toml", MANIFEST);
    s.put("board.ld", SCRIPT);
    s.put(
        "make_table.py",
        "import sys\nwith open(sys.argv[1], 'w') as file:\n    file.write(f'extern const int table[] = {{1, {sys.argv[2]}}};\\n')\n",
    );
    s.put("slow.txt", "# What runs from slow memory.\nsrc/menu/\nsrc/core/setup.cpp\n");
    s.put("src/start.S", ".section .start, \"ax\"\n.arm\n.globl start\nstart: blx run\n b start\n");
    s.put("src/levels.cppm", "export module levels;\nexport constexpr int loudest = 5;\n");
    s.put(
        "src/core/run.cpp",
        "#ifndef CHECKED\n#error the option chooses this folder\n#endif\nimport levels;\nextern const int table[];\n\
         void setup();\nint menu(int);\nint mix(int);\nvolatile int result;\n\
         extern \"C\" void run() { setup(); result = menu(mix(table[1])) + loudest; }\n",
    );
    s.put("src/core/setup.cpp", "extern volatile int result;\nvoid setup() { result = 1; }\n");
    s.put("src/menu/menu.cpp", "int menu(int item) { return item * 3; }\n");
    s.put(
        "src/dsp/mix.cpp",
        "#ifdef CHECKED\n#error the option does not choose this folder\n#endif\n#ifdef __thumb__\n#error this is ARM code\n#endif\n\
         [[gnu::noinline]] int mix(int in) { return in * in; }\n",
    );
    s
}

/// Links what the list names, as another build system would, and says where each function is. The image is the second.
fn link(s: &Space) -> (BTreeMap<String, u32>, Vec<u8>) {
    let list: serde_json::Value = serde_json::from_str(&s.read(".robin/out/release/image.link.json")).unwrap();
    let texts = |key: &str| {
        let entries = list[key].as_array().unwrap().iter();
        entries.map(|e| e.as_str().or(e["path"].as_str()).unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(texts("files"), ["board.ld"]);
    let mut command = Command::new(s.root.join(list["compiler"].as_str().unwrap()));
    command.args(texts("objects")).args(texts("archives")).args(texts("link_flags"));
    let out = command.args(["-Wl,-u,start", "-o", "image.elf"]).current_dir(&s.root).output().unwrap();
    assert!(out.status.success(), "{}", common::stderr(&out));

    let image = std::fs::read(s.root.join("image.elf")).unwrap();
    (symbols(&image), image)
}

/// The symbols of a 32-bit ELF file, whose values keep the bit that marks Thumb code.
fn symbols(elf: &[u8]) -> BTreeMap<String, u32> {
    let word = |at: usize| u32::from_le_bytes(elf[at..at + 4].try_into().unwrap()) as usize;
    let half = |at: usize| u16::from_le_bytes(elf[at..at + 2].try_into().unwrap()) as usize;
    let section = |number: usize| word(32) + half(46) * number;
    let table = (0..half(48)).map(section).find(|at| word(at + 4) == 2).expect("there is a symbol table");
    let names = word(section(word(table + 24)) + 16);
    let entries = (word(table + 16)..word(table + 16) + word(table + 20)).step_by(16);
    let name = |at: usize| {
        let text = &elf[names + word(at)..];
        String::from_utf8_lossy(&text[..text.iter().position(|b| *b == 0).unwrap()]).into_owned()
    };
    entries.map(|at| (name(at), word(at + 4) as u32)).collect()
}

const FAST: u32 = 0x2002_0000;

#[test]
fn each_function_is_in_its_memory_and_in_its_instruction_set() {
    if common::only_clang(WHY) {
        return;
    }
    let s = space();
    s.build(&["release:image"]);
    let (at, _) = link(&s);
    assert_eq!(at["start"], FAST);
    for (name, is_fast, is_thumb) in
        [("run", true, true), ("_Z3mixi", true, false), ("_Z4menui", false, true), ("_Z5setupv", false, true)]
    {
        // An odd address stands for Thumb code.
        assert_eq!((at[name] >= FAST, at[name] % 2 == 1), (is_fast, is_thumb), "{name}: {:#x}", at[name]);
    }
    assert!(s.build(&["release:image"]).list().is_empty());
}

#[test]
fn code_moves_with_the_list_and_new_files_are_found() {
    if common::only_clang(WHY) {
        return;
    }
    let s = space();
    s.build(&["release:image"]);
    s.put("slow.txt", "src/core/setup.cpp\nsrc/dsp/mix.cpp\n");
    s.put("src/extra/new.cpp", "[[gnu::used]] int extra() { return 1; }\n");
    s.edit("src/menu/menu.cpp", "int menu", "[[gnu::noinline]] int menu");
    // It was ARM code by a setting of the other library.
    s.edit("src/dsp/mix.cpp", "#ifdef __thumb__", "#ifndef __thumb__");
    s.edit("robin.toml", "files.\"src/dsp/*.cpp\".flags = [\"-marm\"]\n", "");
    let list = s.build(&["release:image"]).list();
    let expected = ["compile src/dsp/mix.cpp", "compile src/extra/new.cpp", "compile src/menu/menu.cpp"];
    assert_eq!(list.iter().filter(|ran| ran.starts_with("compile")).collect::<Vec<_>>(), expected);
    let (at, _) = link(&s);
    assert!(at["_Z4menui"] >= FAST && at["_Z3mixi"] < FAST, "{at:x?}");
}

#[test]
fn options_reach_the_sources_they_name() {
    if common::only_clang(WHY) {
        return;
    }
    let s = space();
    s.build(&["release:image"]);
    let (_, before) = link(&s);
    let list = s.build(&["release:image", "--option", "limit=8"]).list();
    assert_eq!(list.iter().filter(|ran| ran.starts_with("compile")).count(), 1, "{list:?}");
    assert_ne!(link(&s).1, before);
    let out = s.try_build(&["release:image", "--option", "checked=dsp"]);
    let said = common::stderr(&out);
    assert!(said.contains("the option chooses this folder") && said.contains("does not choose this folder"), "{said}");
}

/// Neither gets anything from the other.
#[test]
fn two_checkouts_link_the_same_image() {
    if common::only_clang(WHY) {
        return;
    }
    let [first, second] = [0, 1].map(|_| {
        let s = space();
        s.build(&["release:image"]);
        link(&s).1
    });
    assert!(first == second);
}

#[test]
fn every_source_gets_the_expected_flags() {
    if common::only_clang(WHY) {
        return;
    }
    space().check_flags("firmware", &["release"]);
}
