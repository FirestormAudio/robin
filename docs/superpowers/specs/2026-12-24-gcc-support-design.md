# GCC support: design

Status: built, and described as built. Covers the compiler interface and GCC on Linux.

## Intent

Robin builds with Clang alone. This lets a toolchain be GCC instead, with the same promises: modules found by scanning,
`import std`, identical bytes in every checkout, and one cache shared by all of them.

Projects that use GCC, on Linux or for firmware, can then use Robin.

### Goals

- A toolchain with `compiler = "g++"` builds libraries, executables, plugins and link lists, and runs tests, on Linux.
- Two checkouts at different paths make identical objects, BMIs, archives and programs, and the second compiles nothing.
- Clang builds do not change: the same command lines and the same cache keys. Existing caches stay valid.
- `robin compdb` works with GCC builds, and serves both clangd and clice.
- What GCC cannot do fails early, with a message that names the setting.

### Not in this version

- GCC on macOS or Windows, and GCC older than 16.1.
- `lto` and `sanitize_ignore` with GCC. (`sanitize` works, as the flag is the same.)
- Header units, which Robin does not build with Clang either.

### What would make it a failure

- Objects or BMIs that depend on the checkout's path or the time, or an absolute path of the workspace in a cache key.
- `if gcc` spread through the runner. Compiler knowledge belongs in one place.
- A BMI of one compiler ever offered to the other.

## What GCC does

Tried with GCC 16.2.1 on x86-64, and read in `gcc/cp/module.cc` of the branch `releases/gcc-16`.

| Finding | Consequence |
|---|---|
| `g++ -E -M -fdeps-format=p1689r5` scans | No `clang-scan-deps` |
| It takes `.cppm` for a linker's input | Every C++ source gets `-x c++` |
| `-fmodules` is not implied by `-std=c++23`, and warns for C | A flag for C++ sources only |
| BMIs are named in a map file, not by flags | One map file for each compile |
| `-g` records the flags in the object, `-fmodule-mapper` and its path too, but not `CXX_MODULE_MAPPER` | The map is named by that variable |
| A BMI's README section holds the working folder and the time. It is outside the checksum, and GCC never reads it | Robin empties it |
| A BMI holds the paths of its direct imports, inside the checksum | Those paths must be the same in every checkout |
| `-fmodule-only` gives the same BMI as a full compile. The BMI's own output path is not in it | The split into BMI and object actions stays |
| With `PWD=/proc/self/cwd` and `-ffile-prefix-map=/proc/self/cwd=.`, objects with `-g` do not name the checkout | No real path in the arguments |
| `-no-canonical-prefixes` through Robin's link gives header paths through the link, but GCC resolves the path of a system header if that makes it shorter | `-fno-canonical-system-headers` too |
| Without a map, GCC takes a header for a module if its own folder `gcm.cache`, in the folder it runs in, has one made of it, and then does not list what the header reads | Every compile gets a map, an empty one too. A scan cannot have one, as GCC then wants every import in it, so a scan that took a header for a module is an error |
| In C sources, GCC takes a precompiled header `x.h.gch` for `x.h` without a look at whether that has changed, and lists neither as read | C sources and assembly get `-imacros /dev/null` as their first flags: after any other file, GCC takes no precompiled header. A specs file whose text mentions `-imacros`, takes it away (`%<i*`) or names an `@file` is refused, whatever the conditions around it, and so is one that replaces the rule that passes them on, as `-###` shows |
| `-###` says which specs files GCC reads, where it looks for programs and what it would run, and starts nothing | Robin asks that, and does not work it out itself |
| `g++` is only a driver; `cc1plus` compiles | The identity covers the programs it starts |
| BMIs are checked against major and minor versions only | Robin's identity has to tell builds apart |
| **A standard header included after an `import` fails** if the module, or one it imports, has much of the standard library: `std`, or a module of one's own with `#include <vector>` in its global part. The other order works | Documented, with a hint on the error; affects unity batches |
| **`module :private;` is not implemented** | Documented; the scan fails with `module already declared` |
| Profiles are named after the object, whose name is another in every run: `-fprofile-use` finds none, and `-fprofile-generate` writes the name into objects | Documented |
| `--coverage`, `-fprofile-arcs` and `-gsplit-dwarf` write the object's name into it, with Clang too | Documented |
| No `--ld-path`, `-flto=thin`, `-fsanitize-ignorelist`, `-fdebug-compilation-dir` | See below |

## Approaches

1. **An enum with four operations (chosen).** `Toolchain` gets a `compiler: Compiler`, either `Clang` or `Gcc`, which
   makes the commands to scan, compile, archive and link. The set is closed, so `match` makes the compiler point out
   each place that a change must cover. An earlier draft had the runner ask some fifteen small questions, such as which
   flag names a BMI. That kept the shape of Clang's commands in the runner, and every oddity would have added a
   question.
2. **A trait with two implementations.** The same boundary with more ceremony. It pays off if others add compilers from
   outside, which nobody has asked for.
3. **A wrapper that takes Clang's flags and starts GCC.** Leaves Robin nearly untouched, but adds a program to install,
   a process for each compile and a second place where paths and errors are translated. It would also hide GCC's own
   behaviour from the cache key.

## In `robin.toml`

```toml
[toolchain.gcc]
root = "/usr"
compiler = "g++"      # the program in `bin`. The default is "clang++"

[toolchain.gcc.std]
manifest = "auto"

[toolchain.arm]
root = "/opt/arm"
compiler = "arm-none-eabi-g++"
```

`compiler` is a file name, without a folder. `clang++` means Clang. Another name with `clang` in it, such as
`clang++-23`, is an error: Clang is chosen by its `root`, as today. Any other name that contains `g++` means GCC, so
`g++-16` and `arm-none-eabi-g++` need no more settings. Anything else is an error. The archiver is found by putting
`gcc-ar` for `g++` in the name: `gcc-ar-16`, `arm-none-eabi-gcc-ar`.

One field was chosen over `kind`, `prefix` and `suffix` because the name says all three. Cross-compilers come with it.

## The compiler interface

A new module, `src/compiler.rs` with a file for each compiler, makes the commands and reads what comes of them. The
runner keeps all that is the same for both: the graph, cache keys, claims, the budget, storage, `check_reads` and what
`robin why` says. It passes on flags from `robin.toml` but adds none of its own.

| Operation | It is given | It returns |
|---|---|---|
| Scan | The flags, the source, a scratch folder | The command, and how to get the P1689 answer and the list of files from what it left |
| Compile | The flags, the source and its language, whether to make an object, a BMI or both, the modules it can reach | The command, where the object, the BMI and the list of files will be, and which files are its own and no input |
| Archive | The members and the output | The command |
| Link | The flags, the inputs, whether it is a plugin, the output | The command, where the list of files will be, and the linker, which the key counts |

**Keys come first.** Robin makes a key before it knows whether it has to run anything. So an operation has two steps:
the first says which arguments count, without a scratch path, and the second makes the command. For Clang, the first
gives just what is in the keys now.

**A compile has an end.** Once the command has run, and before anything is stored, the operation may work on its
outputs. Clang does nothing there, and GCC empties the README. The runner removes the operation's own files, such as the
map.

These are not operations but belong to the same module:

- **Opening a toolchain:** finding its programs, their identity, the version, the flags for every command, and the
  questions of where headers and the standard library's manifest are.
- **The entry for a source in `compile_commands.json`,** which differs from a compile, as [below](#editors).
- **What a compiler cannot do,** asked when a build is resolved, and which flags it refuses, asked when it is planned.
- **Files that only the compiler can find,** which are GCC's specs files.
- **Hints** for the errors of a scan or a compile.

This is what the two do in them:

| | Clang | GCC |
|---|---|---|
| Programs | `clang++`, `clang-scan-deps`, `llvm-ar` | `compiler`, the same for scans, `gcc-ar` |
| Oldest version | 23.1 | 16.1 |
| Every command | As today | `-ffile-prefix-map=/proc/self/cwd=.`, `-fno-canonical-system-headers`, `PWD=/proc/self/cwd`, and `-no-canonical-prefixes` when run by the link |
| C++ only | As today | `-fmodules -x c++` |
| Scan | The answer is on standard output | The answer is in a file, by `-fdeps-file` |
| Compile: imports | `-fmodule-file=name=path` | A map file, by `CXX_MODULE_MAPPER` |
| Compile: a BMI | `--precompile-reduced-bmi`, or `-fmodule-output` | `-fmodule-only`, or a line in the map |
| Archive, if long | `--rsp-quoting=posix @file` | `@file` |
| Link | `--ld-path` | GCC finds its linker itself, and Robin asks which |
| Database entry | With `-fmodule-file=` | Without modules and two flags, and `std` has entries |

`Toolchain.clang` becomes `cxx`, and `scan_deps` becomes `scanner`, which is `cxx` with GCC. `Toolchain.env` has the
variables for its programs. `--sysroot` and `toolchain.flags` work as they do now. BMIs end in `.pcm` or `.gcm`.

## GCC in detail

**Identity.** The hashes of the driver, `gcc-ar`, the `ar` it starts, `cc1plus`, `cc1`, `as`, `collect2`, `lto1`,
`lto-wrapper` and `liblto_plugin.so`. The driver says where they are (`-print-prog-name`, `-print-file-name`). A bare
name in the answer, such as `as` or `ar`, means the one in `<root>/bin`. If there is none, the toolchain is refused,
since Robin could not know which one runs. `cc1` and the three for LTO may be missing. To make GCC start those same
programs, Robin puts `<root>/bin` first on the `PATH` it gives GCC.

Nothing that the driver answers is cached. The answers can change when the driver does not, as when a program is put
where it looks first, or when it is a link into another installation. So it is asked in every build, with the
toolchain's `flags`. The questions run side by side.

The identity also has:

- **The specs files** that GCC reads by itself or by the toolchain's `flags`, those that they include among them. Those
  that other flags name are in the key of each scan, compile, link and command that gets the flags.
- **The shared libraries of `as` and `ar`:** libbfd, libopcodes and libsframe, if they are in `lib` or `lib64` of the
  root. Those elsewhere, such as Debian's, do not count, and neither do those of `cc1plus`, such as GMP.

`-B` names a folder with other programs, so only the toolchain's `flags` can have it. Elsewhere it is refused, and so is
`--prefix`, its other name.

Some things do not count: a plugin that `-fplugin=` names without a path, the `fbdata.afdo` that `-fauto-profile` reads
by itself, the programs that a `-B` in a command's own `run` brings in, and options inside a string for a shell there.
Neither do the linker and the libraries of a command that links with `{cxx}`, with Clang too. A script that gets `{cxx}`
as an argument starts GCC with the user's own `PATH` and `PWD`, since that `PWD` would break a script that changes its
folder.

**Scans.** `-E -M -MF <d> -MT x -Mno-modules -fdeps-format=p1689r5 -fdeps-file=<json> -fdeps-target=x -o /dev/null`.
Both files are in the scratch folder and are read as today. `-Mno-modules` is for C++ only, since `cc1` warns of it. The
scan key gets the compiler through the toolchain's id. If a scan finds a header among the imports, it took that from
`gcm.cache`. That is an error which says to remove the folder, and the scan is not stored.

**Compiles.** Robin writes a map file in the scratch folder with a line `name path` for every module that the compile
can reach, and one for its own if it is an interface. The path of an import is `layout::bmi`, relative to the workspace.
GCC gets it by the variable `CXX_MODULE_MAPPER`: the scratch folder has another name in every run, and as a flag it
would be written into every object with `-g`. The map is not in the key, whose modules already say the same.
`-Mno-modules` keeps the depfile plain. `check_reads` skips the map and files that end in `.gcm`. Every compile gets
`-frandom-seed=<source>`, so that a user's own `-flto` flag gives the same bytes each time.

**BMIs.** Before a BMI is stored, Robin sets its section `.gnu.c++.README` to one zero byte, and moves the string table
and the section table, which follow it, up. No section gets another number, which GCC's own notes warn against. Since
the stored file is then the same everywhere, so is its hash, the path made from it, and the checksum of whatever imports
it. The code checks that the file is a 32-bit ELF in the host's byte order, that there is exactly one such section, and
that only the string table comes after it. If not, the build fails and says that this GCC's modules are not known to
Robin. It never stores such a file as it is.

**Links.** GCC's driver starts `collect2`, which starts a linker: its own, or the one that a `-fuse-ld=` names. That
flag has several spellings and can come from a specs file, and `-print-prog-name=ld` does not follow it reliably. So
Robin asks `-###` with the flags of the link, takes the last `-fuse-ld=` that `collect2` would get, and looks for the
linker where `collect2` does: `real-ld`, `collect-ld` and the named one in the folders that GCC lists, then
`<root>/bin`. A cross-compiler takes `<target>-<name>` if that is there, but for lld, mold and wild. A linker that GCC
was configured with comes before all others.

The key counts that linker, those of its shared libraries that are in `lib` or `lib64` beside it, and the specs files of
the same answer, such as `libgomp.spec` for `-fopenmp`. Links of a build with the same flags share the answer. What
hides the linker is refused: `-wrapper`, `-Wl,@file` and a specs file that replaces `collect2`.

`-Wl,--dependency-file` and `--whole-archive` stay; GNU ld needs to be 2.35 or newer.

**Standard library.** `"auto"` asks `-print-file-name=libstdc++.modules.json` with the platform's flags, which finds the
right one for a cross-compiler's `-mcpu` too.

**Headers after imports.** Robin adds a line to the error of a GCC compile, "with GCC, include standard headers before
the first `import`", if

1. the error is a redefinition or a conflicting declaration,
2. a note to it names an imported module, and
3. it is in another file than the source itself, or the sources of a batch. Otherwise the clash is the source's own, and
   moving its headers would not help.

**Unity batches.** Sources in a batch follow each other in one file, so the headers of the second would come after the
imports of the first. With GCC, a source that has an `import` in its own text stays by itself; the others are batched.
An import that comes by a header is not seen, as batches are made before scans. That fails with the hint above, which
then also names the way out: `unity = 0` for the target.

**What is refused** before anything runs, with the name of the toolchain and the setting: `lto`, `sanitize_ignore`, and
a host other than Linux.

## Editors

No editor reads GCC's BMIs, but clice, and clangd with `--experimental-modules-support`, build modules themselves from
the sources that the database lists. Tried with clice 1.3.2026122108 and clangd 23.1.7:

| Database | clice | clangd | clangd, experimental |
|---|---|---|---|
| Clang, as Robin writes it today | Works | Works | Works, but logs that it found no source for `std` |
| GCC, sources only | Works; it finds `std` by the toolchain | `import` fails | `import std` fails |
| GCC, with an entry for `std` and the changes below | Works | `import` fails | Works |

So for a GCC build, `robin compdb` writes the commands without map files, builds no modules, and adds an entry for each
module of the standard library that a listed source needs, `std` among them. The commands differ from those of the build
in three ways:

- No entry has `-fmodules`. To Clang it asks for modules made of headers, and clangd fails to build those of the C
  library. So GCC cannot run the commands of sources that use modules. It could not without a map either.
- No entry has `-fno-canonical-system-headers`. Clang does not know it, and clang-tidy fails for that.
- The entries of `std` and `std.compat` have `-Wno-reserved-module-identifier`, as in Clang's builds. With `-Werror`,
  clangd would otherwise give up on them.

If files are named, the entries of `std` that they need replace those with the same output, and the others stay, since
other sources may need them. So after a change of flags, old ones stay until `robin compdb` runs without files.

Clang's database stays as it is: plain clangd needs its `-fmodule-file=` flags, and clice does not mind them.

clice picks, of a module's entries, one whose flags go with the importer's. So `robin compdb` lists a module once for
each set of flags that it is built with, its own first, since clangd takes the first. That is done for Clang already,
and holds for GCC too, `std` included. The own entry of `std` has all of the build's flags for it, whichever files are
named and whether or not a program is built.

The README says that clangd needs that option with GCC and clice needs nothing. clang-tidy cannot follow imports of a
GCC build; `clice lint` runs the same checks and can.

## Around it

- **Commands** get `{cxx}`, the build's compiler. `{clang}` stays and means the same with Clang; with GCC it is an error
  that names `{cxx}`. `cxx` can no longer be the name of anything else in braces. The changelog does not say so, as no
  version is out yet.
- **Link lists** of GCC builds get the key `archiver`. `compiler` is the driver, whichever it is. The version stays 1,
  as the format allows new keys. Clang's lists stay as they are, since a list that changes makes other tools link again.
  `files` has the specs files that `link_flags` name, and those that they include, but none of the platform's or the
  toolchain's `flags`.
- **Documentation:** the section "GCC" and the tables in docs/manifest.md; "Requirements", "Editors" and "Limitations"
  in the README; and the changelog's description of the first version.

## Tests

1. **The refactor alone:** a unit test pins Clang's full arguments for a scan, both compiles, an archive and a link
   before the change, and stays the same after it. A cache filled by the old program runs nothing with the new one.
2. **`ROBIN_TEST_COMPILER=gcc`** makes `tests/common` write a GCC toolchain. Tests of behaviour run with both. Those
   that are about Clang's flags, `lto` or ignore lists are skipped by one helper that says why. `ROBIN_TEST_GCC_ROOT`
   and `ROBIN_TEST_GCC` name another folder and program, for `g++-16`.
3. **New for GCC:**
   - Two checkouts whose paths differ in length make the same outputs with `-g`, and the second runs nothing. With a
     cache each, so that both really compile, the outputs are the same too.
   - Modules from both checkouts, `low` of one and `mid` of the other, compile together.
   - Building again a second later gives the same BMI.
   - The README code refuses files that are cut short, have no such section, or have it elsewhere.
   - Another `cc1plus` or linker behind the same driver builds again.
   - `ignorable_flags_are_safe` holds for GCC.
   - Each refused setting gives its message, and a header after an import gives the hint.
   - The database of a GCC build lists `std`, and each of its commands has no map file. Where clice or clangd is there,
     it finds no error in the fixture, and does find one that is put there.
   - A cross-compile with `arm-none-eabi-g++`, skipped where there is none.
4. **CI:** one more set of Linux jobs, on Arch, as the `g++-16` of Ubuntu 26.04 is 16.0.1 and too old.

## Order

1. The interface, with Clang only. It is merged by itself, and is worth having if nothing follows.
2. The manifest field, the identity, scans, compiles and the README code. Libraries build.
3. Links, tests of programs, `import std`, unity batches, refusals.
4. The test suite with both compilers, CI and documentation.

LTO and `sanitize_ignore` can follow. LTO needs thought first: `-flto=auto` would take every core and ignore the limit
that Robin's builds share.

## Risks

- **GCC changes its BMI format.** The checks above fail loudly. CI does not run the oldest supported version, only the
  one that Arch has. An option for this in GCC itself, which a comment in its source wishes for, would remove the need.
  It should be proposed there; the rewrite then stays for older versions only.
- **`/proc/self/cwd` in a process without `/proc`.** Containers have it as a rule. Without it, GCC falls back to the
  real path, and only sharing between checkouts suffers.
- **GCC's modules are younger than Clang's.** Compiler bugs will look like Robin's. The documentation says what is
  known.

## Left to the builder

Function names and signatures, how files are split, the wording of messages, the layout of the map file's name, and
which existing tests need the helper.
