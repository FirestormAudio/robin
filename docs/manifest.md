# The `robin.toml` format

A workspace has a `robin.toml` in its root folder, which says how to build, and usually others in the folders below it,
which say what. The root's can have targets too.

- Paths and patterns start from the folder of their `robin.toml`, except in flags and in what commands and tests run.
  Those start from the root of the workspace.
- In a pattern, `*` stands for any part of a name and `**` for any folders. A pattern does not search hidden folders,
  Cargo's `target` folders, or folders that have a `robin.toml` of their own.
- `{name}` in a flag, a path or an argument stands for something else; see [Names in braces](#names-in-braces).
- A setting or a name that Robin does not know is an error, and so is one that would have no effect.

Tables are written as in `[library.engine]`, where `engine` is the name. The names of libraries, executables, plugins,
link lists, Cargo targets, products and commands have to be unique in the workspace. So do those of platforms, profiles,
builds and options.

## The root

Only the `robin.toml` in the root can have these:

| Field | What it has |
|---|---|
| `min_robin` | The oldest version of Robin that understands the workspace, such as `"0.1"` |
| `rules` | The files that define [rules](rules.md) |
| `toolchain` | [Toolchains](#toolchains) |
| `platform` | [Platforms](#platforms) |
| `profile` | [Profiles](#profiles) |
| `build` | [Builds](#builds) |
| `option` | [Options](#options) |
| `preset` | [Presets](#presets) |
| `tool` | [Tools](#tools) |
| `fetch` | [Dependencies](#dependencies) |

`min_robin` and `rules` are not tables, so they have to come first in the file.

## Toolchains

```toml
[toolchain.clang]
root = ["$MY_LLVM", "/usr"]
sysroot = "xcrun"
```

| Field | Meaning |
|---|---|
| `root` | The [folder](#where-a-toolchain-is) whose `bin` has the compiler |
| `compiler` | The name of the compiler in `bin`. `clang++`, the default, is Clang. Any other name with `clang` in it is an error, as `root` says which Clang to take. Any other name with `g++` in it, such as `g++-16` or `arm-none-eabi-g++`, is [GCC](#gcc). All others are errors |
| `links` | More [folders](#where-a-toolchain-is), by names that then stand for them in braces: `links = { runtimes = "lib/runtimes" }` |
| `sysroot` | The folder with the system's headers and libraries, or `"xcrun"` for the one that Xcode's tools name, which does nothing on other systems |
| `flags` | Flags for every compile and link, before all others. With GCC, `-B` can only be here |
| `std` | Where `import std` comes from |

### Where a toolchain is

`root` and each of the `links` are one folder or a list of them. A folder can begin with an environment variable:

```toml
root = ["$MY_LLVM", "$SHARED_TOOLS/llvm", "tools/llvm"]
```

Robin takes the first whose variable is set and not empty, or that has none. If that folder does not exist, the build
fails: Robin does not go on to the next, which may be another compiler. Relative folders start from the workspace.

Two checkouts share their results if they have the same compiler, wherever each of them has it.

### GCC

```toml
[toolchain.gcc]
root = "/usr"
compiler = "g++"

[toolchain.gcc.std]
manifest = "auto"
```

What to know about it:

- Include the standard library's headers, and headers that include them, before the first `import`. Many of them fail to
  compile after an import of `std`, or of another module that has much of the standard library in it.
- GCC does not have `module :private`. Its error is `module already declared`.
- Profile-guided optimization does not work, since GCC names a profile after the object, whose name is another each
  time. So `-fprofile-use` finds none. With `-fprofile-generate`, objects are different each time they are compiled, and
  programs write their profiles into `.robin/tmp`.
- When run by hand, GCC puts modules in a folder `gcm.cache`. If there is one in the root of the workspace, with a
  module made of a header that a source includes, the build fails and asks you to remove the folder.
- Precompiled headers (`x.h.gch`) are not used, since GCC does not check whether the header has changed since. For
  C and assembly, a specs file that mentions `-imacros` or takes it away, or that replaces GCC's rules for the
  preprocessor, is refused, and so is one that takes flags from an `@file`. Put such flags in `flags` in `robin.toml` instead. For C++, a specs
  file must not take `-fmodules` away: GCC would then use precompiled headers, and Robin does not notice.
- A link with `-wrapper` is refused, since Robin could not tell which linker that starts.

A change to GCC, to the programs that it starts, or to a specs file that it reads builds again what depends on it. That
includes the linker that `-fuse-ld=` names. Robin does not notice a change to these:

- The shared libraries that the compiler itself loads, such as GMP. Those of `as`, `ar` and the linker count only if
  they are in `lib` or `lib64` beside the `bin` of the program, where Debian does not have its `libbfd`.
- A plugin that `-fplugin=` names without a path.
- The profile `fbdata.afdo` that `-fauto-profile` reads if it names no other. Write `-fauto-profile=fbdata.afdo`.
- In a [command](#commands), the linker, the programs in a folder that `-B` names, and what GCC's options name inside a
  string for a shell, such as `-specs=`. List those files in the command's `inputs`.

A script that a command gives `{cxx}` to starts GCC with your own `PATH` and `PWD`. So GCC may take another assembler
from that `PATH`, and with `-g` it writes the path of the workspace into what it makes. Neither happens if `{cxx}` is
the program that the command runs.

## The standard library

`[toolchain.<name>.std]` says where the modules `std` and `std.compat` come from. It has either `manifest` or `command`.

| Field | Meaning |
|---|---|
| `manifest` | The library's `*.modules.json`, or `"auto"` to ask the compiler where it is |
| `command` | A [command](#commands) that writes `std.cppm` and `std.compat.cppm` |
| `include_first` | A header that every C++ source includes before anything else |
| `module_unit_defines` | Defines that only module units get |
| `include_dirs` | Folders that every C++ source searches for system headers |

## Platforms

What programs run on:

| Field | Meaning |
|---|---|
| `toolchain` | The toolchain to build with |
| `use` | [Presets](#presets) whose flags come before the platform's own |
| `flags` | Flags for every source |
| `cxx_flags` | Flags for C++ sources, such as `-std=c++23` |
| `c_flags` | Flags for C sources |
| `defines` | Defines for every source, as in `["DEBUG", "LEVEL=2"]` |
| `link_flags` | Flags for every link |
| `emulator` | A program and its first arguments, which `robin test` puts before each program if this computer cannot run it |

A platform's flags for C++ and its `link_flags` go to every link.

## Profiles

How to compile:

| Field | Meaning |
|---|---|
| `use` | [Presets](#presets) whose flags come before the profile's own |
| `flags` | Flags for every source |
| `cxx_flags` | Flags for C++ sources |
| `c_flags` | Flags for C sources |
| `defines` | Defines for every source |
| `link_flags` | Flags for every link |
| `speed` | Flags for code that is to be fast, which is all that does not say otherwise with `optimize` |
| `size` | Flags for targets and sources with `optimize = "size"` |
| `debug` | Flags for those with `optimize = "debug"` |
| `lto` | `"thin"` or `"full"`, to optimize when linking. Only with Clang |
| `sanitize` | The compiler's names of the sanitizers to build with |
| `sanitize_ignore` | A file that says what they leave out, in Clang's format. Only with Clang |
| `sanitize_all` | `true` if they are also to check fetched code and the standard library |

A profile with none of `speed`, `size` and `debug` does not optimize. One that has any of them needs each that its
targets ask for, and `speed` for those that ask for none. It can be empty: `speed = []`.

## Sanitizers

A profile can build with the compiler's sanitizers:

```toml
[profile.checked]
sanitize = ["address", "undefined"]
sanitize_ignore = "sanitize.txt"              # optional, and only with Clang: what they leave out
flags = ["-g", "-fno-sanitize-recover=all"]   # stop at the first fault, so that its test fails
```

This checks your own code, and links the sanitizer's library into every program. Fetched code and the standard library's
modules are left out, since a fault there is seldom yours. For a sanitizer that needs to see everything, as `thread`
does, set `sanitize_all = true`. The profile's `flags` come later on the command line, so `-fno-sanitize=vptr` takes a
single check out again.

## Builds

A platform and a profile, under the name that `robin build` takes:

```toml
[build.release]
platform = "native"
profile = "optimized"
options = { log = "off" }
```

| Field | Meaning |
|---|---|
| `platform` | The platform |
| `profile` | The profile |
| `options` | Values of options in this build |
| `hosts` | The systems that the build is meant for: `linux`, `macos` or `windows`. Without it, all of them. `robin check` leaves out the builds for other systems, unless you name them |

## Options

Something that a build or `--option name=value` can choose:

```toml
[option.log]
values = ["off", "errors", "all"]
default = "errors"
```

| Field | Meaning |
|---|---|
| `values` | All the values there are. Without it, the option takes any text, or a list if `default` is one |
| `default` | What it is if nobody chooses |

`{log}` stands for its value, and `{log.index}` for the value's place in the list, from 0. A target can also have
[settings for one value](#settings-for-some-builds).

Options without `values` are for what cannot be foreseen:

```toml
[option.song]
default = ""

[option.checked]
default = ["memory", "util"]

[library.engine]
sources = ["**/*.cpp"]
when.song.set.defines = ['SONG="{song}"']
files."{checked}/**/*.cpp".flags = ["-fsanitize=undefined"]
```

`when.song.set` applies if the option is not empty. Texts and items cannot have braces. `--option` separates the items
of a list with `;` or `,`, as in `--option checked=memory,gui`. Only patterns of `files` can use a list: the pattern
stands for one with each item, in which `*` and the like mean themselves. Several targets can share such an option. An
item that matches the sources of none of them is an error.

## Presets

A preset is a bundle of settings under a name. A target, a platform, a profile or another preset takes it with `use`:

```toml
[preset.strict]
flags = ["-Wall", "-Wextra", "-Werror"]
when.release.defines = ["NDEBUG"]

[library.engine]
use = ["strict"]
sources = ["*.cpp"]
```

They apply in the order of `use`, and the target's own settings come after them. [Targets](#targets) says which settings
they can have. A preset can only be used where all of its settings mean something. For platforms and profiles those are
`flags`, `cxx_flags`, `c_flags`, `defines` and `link_flags`.

## Tools

Programs of this computer that commands and tests run:

```toml
[tool.python]
find = ["python3", "python"]
```

| Field | Meaning |
|---|---|
| `find` | Names to look for on `PATH`. The first that is there is taken |

`{python}` then stands for its path. A new version of a tool makes the commands that name it run again.

## Dependencies

Code that Robin fetches, either a commit of a Git repository or an archive:

```toml
# robin.toml
[fetch.fmt]
git = "https://github.com/fmtlib/fmt"
commit = "0123456789abcdef0123456789abcdef01234567"   # a full commit ID, not a branch or tag
manifest = "deps/fmt.toml"                            # its robin.toml, if it has none of its own

[fetch.zlib]
url = "https://example.com/zlib.tar.gz"               # a .tar, .tar.gz, .tar.xz or .zip archive
sha256 = "..."
```

| Field | Meaning |
|---|---|
| `git` | The repository's address |
| `commit` | The full ID of the commit, not a branch or tag |
| `submodules` | `true` to get the repository's submodules too |
| `url` | The address of a `.tar`, `.tar.gz`, `.tar.xz` or `.zip` archive |
| `sha256` | The archive's hash |
| `manifest` | A file in the workspace that takes the place of the dependency's `robin.toml` |

`git` needs `commit`, and `url` needs `sha256`. The targets of a dependency can be used like the workspace's own, and
`{name}` stands for its folder. Its tests are left out, and it cannot use rules.

Robin fetches a dependency only when a target you build may use it, and once for all checkouts. This needs `git` or
`curl`. If you change files in `.robin/fetch`, Robin puts them back and says so.

## Commands

`[command.<name>]` runs a program to generate files:

```toml
[command.tables]
run = ["{python}", "scripts/tables.py", "--output", "{out}/tables.h"]
inputs = ["scripts/tables.csv"]
outputs = ["tables.h"]

[library.engine]
sources = ["*.cpp"]
include_dirs = ["{tables}"]
```

| Field | Meaning |
|---|---|
| `run` | The program and its arguments. It runs in the root of the workspace |
| `inputs` | Files and patterns that it reads, from the folder of the `robin.toml` |
| `outputs` | The files that it writes, all of them in the folder `{out}` |
| `depfile` | One in `{out}` that lists more files it has read, as `clang -MD` writes it |

`{tables}` stands for the folder of its outputs, so `"{tables}/tables.cpp"` can be one of a target's `sources`. A
command runs again when an input, a file that `run` names, a tool or its arguments change. What it says is shown, and it
fails if it does not exit with 0. `robin build --check-inputs` finds inputs that are missing here.

If a command links with `{cxx}`, neither the linker nor the libraries that it finds count by themselves. List them in
`inputs` or the `depfile`.

## Targets

| Table | What it makes in `.robin/out/<build>` |
|---|---|
| `[library.x]` | The static library `libx.a` |
| `[executable.x]` | The program `x` |
| `[plugin.x]` | `x.so`, or `file`: a module that a program loads while it runs |
| `[cargo.x]` | `libx.a`, built by Cargo from the package in the same folder |
| `[link_list.x]` | `x.link.json`, which tells [another linker](link-lists.md) what to link |

Lists add up: a target has those of its presets, then its own, then those of its `when` blocks that apply. Of settings
with a single value, the last one counts.

| Setting | For | Also in | Meaning |
|---|---|---|---|
| `use` | all | presets | Presets to take settings from |
| `only` | all |  | The platforms, profiles and builds that have the target. All others leave it out |
| `variant_of` | libraries |  | The library that this one is, compiled again with other flags |
| `sources` | libraries, executables and plugins | presets, `when` | Files, patterns and [lists](#lists-of-sources). Patterns skip headers |
| `exclude` | libraries, executables and plugins | presets, `when` | The same, for those of its sources that it is not to have, wherever they come from |
| `flags` | libraries, executables and plugins | presets, `when`, variants | Flags for all of its sources |
| `cxx_flags` | libraries, executables and plugins | presets, `when`, variants | Flags for its C++ sources |
| `c_flags` | libraries, executables and plugins | presets, `when`, variants | Flags for its C sources |
| `defines` | libraries, executables and plugins | presets, `when`, variants | Defines for its own sources |
| `include_dirs` | libraries, executables and plugins | presets, `when` | Folders with headers for its own sources |
| `system_include_dirs` | libraries, executables and plugins | presets, `when` | The same, without warnings from those headers |
| `optimize` | libraries, executables and plugins | presets, `when`, variants | `"speed"`, `"size"` or `"debug"`: which flags of the profile to compile with |
| `unity` | libraries, executables and plugins | presets, `when` | How many C++ sources to compile as one. 0 and 1 compile each by itself |
| `files` | libraries, executables and plugins | presets, `when` | [Settings of single sources](#settings-of-single-sources) |
| `deps` | all | presets, `when` | Libraries that it uses, and that whoever uses it can use through it |
| `private_deps` | libraries, executables and plugins | presets, `when` | Libraries that only its own sources use |
| `compile_deps` | libraries, executables and plugins | presets, `when` | Libraries whose headers and modules its sources use, but which it is not linked with |
| `link_deps` | all | presets, `when` | Libraries that it is linked with, but whose headers and modules its sources do not see |
| `link_whole` | executables, plugins and link lists | presets, `when` | Libraries of which it gets every object, also those that nothing calls |
| `link_flags` | all | presets, `when` | Flags for the link of everything that this is part of |
| `system_libs` | all | presets, `when` | Libraries of the system to link with, as in `["m", "pthread"]` |
| `public.defines` | libraries and cargo targets | presets, `when` | Defines for its own sources and for those of whoever uses it |
| `public.include_dirs` | libraries and cargo targets | presets, `when` | The same for folders with headers |
| `public.system_include_dirs` | libraries and cargo targets | presets, `when` | The same, without warnings from those headers |
| `file` | plugins |  | The name of the file, if it is not that of the target |
| `package` | cargo targets | presets, `when` | The package, if it is not named like the target |
| `profile` | cargo targets | presets, `when` | Cargo's profile. The default is `release` |
| `features` | cargo targets | presets, `when` | The package's features to turn on |
| `target` | cargo targets | presets, `when` | What to compile for, by Rust's name of it |

Sources can be C++ (`.cpp`, `.cc`, `.cxx`, `.c++`, and `.cppm`, `.ccm`, `.cxxm`), C (`.c`) and assembly (`.s`, and `.S`
for the preprocessor). Whether a C++ source is a module, and what it imports, Robin finds out itself. A source can
import the modules of its own target, of the libraries that the target lists, and of those that these pass on.

`link_whole` lists the library by itself; it need not be in `deps` too unless the sources use it.

## Unity batches

`unity = 8` in a library or preset compiles its C++ sources eight at a time, in their listed order. Module units and
sources with settings of their own under `files` are still compiled one by one. With GCC, so are sources that import.

## Variants

A variant is a library compiled again with other flags:

```toml
[library.filters_fma]
variant_of = "filters"
flags = ["-mfma"]
```

It has the sources, dependencies and public settings of `filters`, and can add `flags`, `c_flags`, `cxx_flags`,
`defines` and `optimize`. A program that lists it, or gets it through a library, is linked with it in place of `filters`
everywhere. Other programs keep the original.

The variant's settings are only for its own sources. Whoever imports a module of `filters` always gets the original's
interface, even in a program with the variant. So use `defines` only for what is inside source files, not for anything
that changes an exported declaration or an inline function.

## Plugins

A plugin is a module that a program loads while it runs, on Linux and macOS:

```toml
[plugin.reverb]
file = "reverb.clap"        # `reverb.so` if this is left out
sources = ["entry.cpp"]
deps = ["effects"]
```

On Linux, everything in it has to be compiled with `-fPIC`, for example by the platform's `flags`. A test gets its path
from `{reverb}` in `args` or `env`.

## Rust

Robin runs Cargo for the Rust parts of a program. The package must be a static library:

```toml
# parser/robin.toml, beside the package's Cargo.toml
[cargo.parser]
package = "my-parser"                  # if it is not named like the target
profile = "release"                    # the default
features = ["simd"]
system_libs = ["pthread", "dl", "m"]   # what Rust's standard library needs on Linux
public.include_dirs = ["include"]      # its C headers
```

A library or executable lists it in `deps` like any other. Cargo decides whether there is anything to compile, and
programs are linked again only if the library has changed. Robin's cache does not hold the results of Cargo.

## Lists of sources

In `sources` and `exclude`, `"@cold.txt"` stands for what the file `cold.txt` lists, one entry on each line:

```
# Code that seldom runs
menu/
about.cpp
settings/*.cpp
```

A line is a path, a pattern, or a folder, which ends in `/` and stands for all sources in it and in the folders below.
All of them start from the folder that the list is in. As patterns do, a folder leaves out those below it that have a
`robin.toml` of their own. Empty lines and those that start with `#` do not count.

With two targets, a list can split a folder:

```toml
[library.app]
sources = ["**/*.cpp"]
exclude = ["@cold.txt"]

[library.cold]
sources = ["@cold.txt"]
optimize = "size"
```

An entry of `exclude` that takes nothing away is an error, and so is one that leaves a target without sources.

## Settings of single sources

```toml
[library.engine]
sources = ["*.cpp"]
files."fft*.cpp".flags = ["-ffast-math"]
```

`files` has settings for those sources that match a path or pattern, which come after the target's own:

| Field | Meaning |
|---|---|
| `flags` | Flags |
| `defines` | Defines |
| `optimize` | As for targets |

## Settings for some builds

`when` has settings that apply only with one platform, profile, build or value of an option:

```toml
[library.engine]
sources = ["*.cpp"]
when.arm.sources = ["neon/*.cpp"]
when.release.defines = ["NDEBUG"]
when.log.all.defines = ["LOG_ALL"]
```

If several apply, those for the platform come first, then the profile's, the build's and the options'. Blocks cannot
be inside others.

## Products

A product is what a command makes from the programs and [link lists](link-lists.md) of a build, such as an installer or
the image for a device:

```toml
[tool.python]                      # in the root's robin.toml
find = ["python3", "python"]

[product.image]
run = ["{python}", "scripts/image.py", "{app}", "{out}"]
outputs = ["app.img", "app.map"]
```

`robin build release:image` builds `app`, runs the command in the root of the workspace, and puts the files in
`.robin/out/release`. `robin build release` makes all of the build's products too.

| Field | Meaning |
|---|---|
| `run` | The program and its arguments |
| `env` | Environment variables to set, besides those that Robin was started with |
| `outputs` | The files that it writes, all of them in the folder `{out}`, which is empty at first |
| `only` | The platforms, profiles and builds that have it, of those that have all it names |

`{name}` in `run` and `env` is the full path of an executable, plugin, link list or [tool](#tools) of that name, and
`{jobs}` is how many jobs the command may run at once.

Robin does not know what the command reads, so it runs every time. Different products, and the same product in different
builds, can be made at the same time: if the command keeps files outside `{out}`, they need to be in different places.
An output that is a link becomes a copy of the file it leads to.

The files of the last time are removed before anything is built: what is there afterwards is new, and if something
fails, nothing is there. Only a mistake in the request or in a `robin.toml`, for which Robin exits with 2, may leave
them.

## Tests

`[test.<name>]` runs a program in the root of the workspace. It has passed if that exits with 0 in time and leaves no
other processes running.

| Field | Meaning |
|---|---|
| `run` | An executable of the workspace or a [tool](#tools) |
| `args` | Its arguments |
| `env` | Environment variables to set |
| `labels` | Names for `--label` and `--exclude-label` |
| `only` | The platforms, profiles and builds that have it, of those that have its program |
| `timeout` | How many seconds it may take. The default is 300 |
| `output` | A file in `.robin/out/<build>` that gets what it prints, if it passes, without its error messages |

`robin test debug voice` runs the tests whose names contain `voice`. If a program is called exactly that, its tests run
too.

If this computer cannot run the programs of a platform itself, the platform names an emulator that can. `robin test`
puts these words before each program. The first is a program on `PATH`, or a path in the workspace if it has a slash:

```toml
[platform.arm]
toolchain = "clang"
flags = ["--target=arm-linux-gnueabihf"]
cxx_flags = ["-std=c++23"]
emulator = ["qemu-arm", "-L", "/usr/arm-linux-gnueabihf"]
```

`run` can also name a tool, for a test that is a script. It runs without the emulator:

```toml
# robin.toml
[tool.python]
find = ["python3", "python"]     # the first of these on PATH

[test.style]
run = "python"
args = ["scripts/check_style.py"]
```

`{name}` in `args` and `env` is the path of an executable or tool of that name. An executable is built first:

```toml
[test.size]
run = "python"
args = ["scripts/check_size.py", "{hello}"]
```

## Names in braces

| Text | Stands for | Where |
|---|---|---|
| `{option}` | The value of the option | Everywhere but in patterns. If it is a list, only in patterns of `files` |
| `{option.index}` | The place of that value in the option's `values` | Everywhere |
| `{root}` | The folder of the build's toolchain | Everywhere |
| `{link}` | One of the toolchain's `links` | Everywhere |
| `{dependency}` | The folder of a fetched dependency | Everywhere |
| `{command}` | The folder of a command's outputs | Everywhere but in products and tests |
| `{tool}` | The path of the tool | Commands, products and tests |
| `{program}` | The path of an executable or plugin | Products and tests |
| `{link list}` | The path of the file | Products |
| `{out}` | The folder that a command or product writes to | Commands and products |
| `{jobs}` | How many jobs it may run at once | Products |
| `{cxx}` | The build's compiler | Commands |
| `{clang}` | The same, if it is Clang. With GCC it is an error | Commands |
| `{flags}` | The flags that every C++ compile starts with, each as an argument of its own | Commands |

`out`, `jobs`, `root`, `cxx`, `clang` and `flags` cannot be names of anything else that can be in braces, and no two of
those can have one name.

## The order of flags

1. The toolchain's flags
2. The platform's: `flags`, `cxx_flags` or `c_flags`, `defines`
3. The profile's: `sanitize`, then the same three, and `lto`
4. The profile's `speed`, `size` or `debug`
5. The target's, with those of its presets first: `flags`, `cxx_flags` or `c_flags`
6. The source's own
7. Defines and folders of the target and of the libraries it uses

Where flags contradict each other, the compiler mostly goes by the last one.
