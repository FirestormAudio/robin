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
link lists, Cargo targets and commands have to be unique in the workspace. So do those of platforms, profiles, builds and
options.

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
root = "/usr"
root_env = "MY_LLVM"
sysroot = "xcrun"
```

| Field | Meaning |
|---|---|
| `root` | The folder that holds `bin/clang++` |
| `root_env` | An environment variable that takes the place of `root` if it is set |
| `links` | More folders, by names that then stand for them in braces: `links = { runtimes = "lib/runtimes" }` |
| `sysroot` | The folder with the system's headers and libraries, or `"xcrun"` for the one that Xcode's tools name, which does nothing on other systems |
| `flags` | Flags for every compile and link, before all others |
| `std` | Where `import std` comes from |

## The standard library

`[toolchain.<name>.std]` says where the modules `std` and `std.compat` come from. It has either `manifest` or `command`.

| Field | Meaning |
|---|---|
| `manifest` | The library's `*.modules.json`, or `"auto"` to ask Clang where it is |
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
| `lto` | `"thin"` or `"full"`, to optimize when linking |
| `sanitize` | Clang's names of the sanitizers to build with |
| `sanitize_ignore` | A file that says what they leave out, in Clang's format |
| `sanitize_all` | `true` if they are also to check fetched code and the standard library |

A profile with none of `speed`, `size` and `debug` does not optimize. One that has any of them needs each that its targets
ask for, and `speed` for those that ask for none. It can be empty: `speed = []`.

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

## Options

Something that a build or `--option name=value` can choose:

```toml
[option.log]
values = ["off", "errors", "all"]
default = "errors"
```

| Field | Meaning |
|---|---|
| `values` | All the values there are |
| `default` | The one it has if nobody chooses |

`{log}` stands for its value, and `{log.index}` for the value's place in the list, from 0. A target can also have
[settings for one value](#settings-for-some-builds).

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

`{tables}` stands for the folder of its outputs, so `"{tables}/tables.cpp"` can be one of a target's `sources`. A command
runs again when an input, a file that `run` names, a tool or its arguments change. What it says is shown, and it fails if
it does not exit with 0. `robin build --check-inputs` finds inputs that are missing here.

## Targets

| Table | What it makes in `.robin/out/<build>` |
|---|---|
| `[library.x]` | The static library `libx.a` |
| `[executable.x]` | The program `x` |
| `[plugin.x]` | `x.so`, or `file`: a module that a program loads while it runs |
| `[cargo.x]` | `libx.a`, built by Cargo from the package in the same folder |
| `[link_list.x]` | `x.link.json`, which tells [another linker](link-lists.md) what to link |

Lists add up: a target has those of its presets, then its own, then those of its `when` blocks that apply. Of settings with
a single value, the last one counts.

| Setting | For | Also in | Meaning |
|---|---|---|---|
| `use` | all | presets | Presets to take settings from |
| `only` | all |  | The platforms, profiles and builds that have the target. All others leave it out |
| `variant_of` | libraries |  | The library that this one is, compiled again with other flags |
| `sources` | libraries, executables and plugins | presets, `when` | Files and patterns. Patterns skip headers |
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
for the preprocessor). Whether a C++ source is a module, and what it imports, Robin finds out itself. A source can import
the modules of its own target, of the libraries that the target lists, and of those that these pass on.

`link_whole` lists the library by itself; it need not be in `deps` too unless the sources use it.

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

## Tests

`[test.<name>]` runs a program in the root of the workspace. It has passed if that exits with 0 in time and leaves no other
processes running.

| Field | Meaning |
|---|---|
| `run` | An executable of the workspace or a [tool](#tools) |
| `args` | Its arguments |
| `env` | Environment variables to set |
| `labels` | Names for `--label` and `--exclude-label` |
| `only` | The platforms, profiles and builds that have it, of those that have its program |
| `timeout` | How many seconds it may take. The default is 300 |
| `output` | A file in `.robin/out/<build>` that gets what it prints, if it passes |

## Names in braces

| Text | Stands for | Where |
|---|---|---|
| `{option}` | The value of the option | Everywhere |
| `{option.index}` | The place of that value in the option's list | Everywhere |
| `{root}` | The folder of the build's toolchain | Everywhere |
| `{link}` | One of the toolchain's `links` | Everywhere |
| `{dependency}` | The folder of a fetched dependency | Everywhere |
| `{command}` | The folder of a command's outputs | Everywhere but in tests |
| `{tool}` | The path of the tool | Commands and tests |
| `{program}` | The path of an executable or plugin | Tests |
| `{out}` | The folder that a command writes to | Commands |
| `{clang}` | The build's `clang++` | Commands |
| `{flags}` | The flags that every C++ compile starts with, each as an argument of its own | Commands |

`out`, `root`, `clang` and `flags` cannot be names of anything else that can be in braces, and no two of those can have
one name.

## The order of flags

1. The toolchain's flags
2. The platform's: `flags`, `cxx_flags` or `c_flags`, `defines`
3. The profile's: `sanitize`, then the same three, and `lto`
4. The profile's `speed`, `size` or `debug`
5. The target's, with those of its presets first: `flags`, `cxx_flags` or `c_flags`
6. The source's own
7. Defines and folders of the target and of the libraries it uses

Where flags contradict each other, Clang mostly goes by the last one.
