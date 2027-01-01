# Robin

[![CI](https://github.com/FirestormAudio/robin-build/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/FirestormAudio/robin-build/actions/workflows/ci.yml)

ROBIN (Reusable Objectstore Build INfrastructure) is a build system for C++23 and C++26 modules, written in
Rust and designed around Clang. It also works with GCC on Linux.

- **Modules without setup.** Robin scans your sources to find what they import, including `import std`. You never list
  modules or their order.
- **A shared cache.** Results are stored by content and shared by every checkout on the machine. A second checkout or a
  branch you have built before compiles nothing again.
- **Identical output.** The same sources give the same bytes, whichever folder they are built in.
- **Considerate of your machine.** Builds that run at the same time share one limit on cores and memory.
- **Fast when idle.** Checking 3,000 up-to-date sources takes less than a tenth of a second on a 32-core Linux machine.

## Requirements

- Clang 23.1 or newer, with `clang-scan-deps`, `llvm-ar` and `lld`, or, on Linux, GCC 16.1 or newer (tried with 16.2),
  which a toolchain's [`compiler`](docs/manifest.md#gcc) names. The `g++-16` of Ubuntu 26.04 is 16.0.1, which is too
  old. If GCC links with GNU `ld`, that has to be 2.35 or newer
- Linux, macOS or Windows (on Windows, for cross-compiling only)
- Rust 1.97 or newer, to build Robin itself

## Installation

```sh
git clone https://github.com/FirestormAudio/robin-build
cargo install --path robin-build
```

## Getting started

[examples/hello](examples/hello) has a small workspace to copy.

A workspace has a `robin.toml` in its root folder that says how to build:

```toml
# robin.toml
[toolchain.clang]
root = "/usr"            # the folder that holds bin/clang++
sysroot = "xcrun"        # on macOS, use the SDK that xcrun finds

[toolchain.clang.std]
manifest = "auto"        # find the standard library's modules

[platform.native]
toolchain = "clang"
cxx_flags = ["-std=c++23"]

[profile.dev]
flags = ["-g"]
speed = ["-Og"]

[build.debug]
platform = "native"
profile = "dev"
```

Folders below it have their own, which say what to build:

```toml
# greet/robin.toml
[library.greet]
sources = ["*.cppm"]
```

```cpp
// greet/greet.cppm
export module greet;
import std;

export std::string greet(std::string_view name) {
	return std::format("Hello, {}!", name);
}
```

```toml
# hello/robin.toml
[executable.hello]
sources = ["main.cpp"]
deps = ["greet"]
```

```cpp
// hello/main.cpp
import std;
import greet;

int main() {
	std::println("{}", greet("world"));
}
```

Then build and run it:

```sh
robin build debug
.robin/out/debug/hello
```

The library is written to `.robin/out/debug/libgreet.a`. Robin keeps all its files for a workspace in `.robin`,
which Git ignores. It removes those that no build has used for two weeks, the outputs of targets that no longer
exist, and, after an hour, the archives that no [link list](docs/link-lists.md) names any more.

Robin starts nothing new after a failure. With `--keep-going`, or `-k`, it does all the work that does not depend on
what failed, and then shows every error.

## Tests

A test runs a program, and fails if that does not exit with 0:

```toml
# hello/robin.toml
[test.hello]
run = "hello"
```

```sh
robin test debug                 # build and run all tests with the build `debug`
robin test debug greet 'net*'    # those whose names contain `greet` or start with `net`
robin test debug net_tests       # also all tests that run the program `net_tests`
robin test debug --label fast --junit results.xml
robin test debug --keep-going    # if some do not build, run the others; those count as failed
```

## What else it does

[The `robin.toml` format](docs/manifest.md) describes every table and setting. Among them are:

- [Options](docs/manifest.md#options), [presets](docs/manifest.md#presets) and settings for [some
  builds](docs/manifest.md#settings-for-some-builds) only
- [Commands](docs/manifest.md#commands) that generate sources, and [rules](docs/rules.md), which are target kinds of
  your own in [Starlark](https://github.com/bazelbuild/starlark)
- [Dependencies](docs/manifest.md#dependencies) that Robin fetches, pinned by their contents
- [Sanitizers](docs/manifest.md#sanitizers), [unity batches](docs/manifest.md#unity-batches) and
  [variants](docs/manifest.md#variants), which are libraries compiled again with other flags
- [Plugins](docs/manifest.md#plugins), [Rust libraries](docs/manifest.md#rust) through Cargo, and [link
  lists](docs/link-lists.md) for programs that another tool links
- [Products](docs/manifest.md#products), which a command of yours makes from programs and link lists
- Tests for other processors, in an [emulator](docs/manifest.md#platforms)

## Usage

```sh
robin build debug                      # everything in the build `debug`
robin build debug:greet release        # one library of one build, and all of another
robin build debug --option log=trace   # set an option that robin.toml declares, for this run only
```

`robin build debug --check-inputs` runs every command once more in a folder with only the files that it declares, and
fails if that makes a difference. Files outside the workspace that a command names by their full path are not noticed.

`robin list` prints the builds of a workspace and the options they can be changed with. `robin why debug` says what the
last build of `debug` did again and what had changed; `robin why debug greet` says it of one target or source.

```sh
robin check                            # look for mistakes in every build that is for this system
robin check debug --fix                # add the libraries that `deps` lacks in the build `debug`
```

`robin check` reads the sources and compares their imports with the `robin.toml` files, for all builds at once. It
compiles nothing, but runs the commands that make sources. With `--fix`, it adds each library that is missing to the
`deps` of the target that needs it. If that would make a `robin.toml` or a build wrong, such as with a cycle, it leaves
the file as it was and says why.

`robin build --help` lists all the options. Robin exits with 0 if all went well, 1 if a build or a test failed, and 2
for a mistake in the request or in a `robin.toml`.

### Editors

```sh
robin compdb debug                     # write compile_commands.json for every source in the build `debug`
robin compdb debug greet/greet.cppm    # replace only the commands of these sources
```

[clangd](https://clangd.llvm.org), [clice](https://github.com/clice-io/clice), clang-tidy and similar tools read this
file. Robin links nothing for it. If it finds an error in some code, it says so, still writes the commands, and exits
with 3.

With Clang, Robin also builds the modules that the commands need, so that `import` works. clangd and clang-tidy read
those. They have to be of the same version as the Clang of the build, and after you change a module's interface, run
`robin compdb` again to see the change in the sources that import it.

clice builds the modules itself, so neither applies to it. For its sake, a module that is imported with other flags than
its own is in the file once for each set of flags. clangd takes the first, which is the module's own, and clang-tidy
checks the module once for each.

With GCC, Robin builds no modules here, since none of these tools can read GCC's. The commands of sources that use
modules are for editors, and do not run as they are.

- clice needs nothing more.
- clangd needs the option `--experimental-modules-support`.
- clang-tidy cannot check sources that import modules. `clice lint` runs the same checks, and can.

The file then also lists the modules of the standard library that your sources need. After a change of flags or of the
toolchain, run `robin compdb` without files. Otherwise old commands for those modules stay in the file.

#### Build database

`compile_commands.json` does not say which target a source belongs to, so an editor has to guess which build of a module
an import means. `robin compdb debug --build-database` writes `build_database.json` too, which says so, in the format of
[P2977R2](https://www.open-std.org/jtc1/sc22/wg21/docs/papers/2024/p2977r2.html). This is experimental: no released
editor reads the file yet, and it may change with the paper.

- A set is a library with one set of the flags that its modules share with their importers. The one with the library's
  own flags has its name, such as `text`, and others are named like `text@1a2b3c4d`.
- With Clang, `provides` names the module files that Robin has built. With GCC it builds none for editors, so there is no
  file at those paths.
- The file is about one build. If you name sources of another, the sets that differ between the two are replaced.
- It has absolute paths, as `compile_commands.json` does. Add both to your `.gitignore`.

### For scripts

`robin query debug` prints the targets, sources, flags, included files, imports and tests of a build as JSON, without
compiling anything. [docs/query.md](docs/query.md) describes the format.

## Configuration

| Variable | Meaning | Default |
|---|---|---|
| `ROBIN_CORES` | Cores that all running builds share | All cores |
| `ROBIN_MEMORY` | The most memory that all running builds share, such as `16G` | 75% of the machine's memory |
| `ROBIN_FETCH_TIMEOUT` | Seconds that a server may stay silent during a fetch | 60 |
| `ROBIN_CACHE_SIZE` | How large the cache may grow, such as `50G` | 20 GB |
| `ROBIN_CACHE` | The cache folder | `~/.cache/robin`, `~/Library/Caches/robin` or `%LOCALAPPDATA%\robin` |

On Linux and Windows, Robin also leaves room for other programs. It starts an action only if it expects 5% of the
machine's memory to stay free, going by what the action took the last time. Each running build can always have one
action, however little is free. In a container, this is usually about the memory of the host.

On Linux, the cache follows `XDG_CACHE_HOME` if that is set. When a build ends with the cache above its limit, Robin
removes what was not used for the longest time, down to 80% of the limit. It keeps what running builds have used. You
can delete the folder whenever no build is running.

## Compatibility

Until version 1.0, a new minor version of Robin, such as 0.2, may change what a `robin.toml` or a rule means or no
longer accept it, and a patch version does not. The [changelog](CHANGELOG.md) names every such change and what to write
instead. A workspace can say which version it needs, so that an older Robin says so rather than misunderstand it:

```toml
# robin.toml
min_robin = "0.1"
```

The JSON that `robin query` prints and a link list each have a version of their own, which changes when a program that
reads them would have to.

## Limitations

- `robin test` does not work on Windows, where Robin only cross-compiles.
- Libraries are static. Robin does not link shared libraries.
- Linking needs `ld.lld` beside Clang, except on macOS, where Robin uses the system's linker.
- Two Cargo targets in one program can clash, since each holds a copy of Rust's standard library. One package that
  uses both avoids that.
- Robin sees which files inline assembly reads with `.incbin` or `.include` only if they are named in a string. It warns
  about names that a macro makes.
- With some versions of Clang, such as 23.1.7, a file that `#embed` reads has to be named in the directive itself, not
  by a macro. Otherwise the build fails and names the file.
- On Linux, a process that a test starts in a session of its own and without its environment is not noticed.
- On a Mac, a process that a test starts in a session of its own is stopped if the test times out, but not noticed if
  the test ends by itself.
- Flags that read more flags from a file (`@file` and `--config`) are refused.
- With `--coverage`, `-fprofile-arcs` or `-gsplit-dwarf`, objects are different each time they are compiled, and the
  `.gcno` or `.dwo` files are not kept. Programs write their `.gcda` files into `.robin/tmp`.
- With GCC, there is no `lto` and no `sanitize_ignore`, and [some other things](docs/manifest.md#gcc) are different.
- Changing a generated header recompiles every source that has the header's folder on its include path.

## Development

```sh
cargo test
```

The tests use the Clang in `/usr`. Set `ROBIN_TEST_LLVM` to use another. With `ROBIN_TEST_SMALL_STD=1` they take the
small standard library that they use on Windows.

With `ROBIN_TEST_COMPILER=gcc` they use the `g++` in `/usr`, and leave out what is only about Clang. Set
`ROBIN_TEST_GCC` if it has another name, and `ROBIN_TEST_GCC_ROOT` if it is in another folder.

One test needs clice: `ROBIN_TEST_CLICE=/path/to/clice cargo test --test compdb -- --ignored`.

`tests/run.sh` runs them faster, several test programs at a time. `tests/expected` has the flags that some of the tests'
sources have to be compiled with. If a change to them is right, run the tests with `ROBIN_UPDATE_EXPECTED=1` and commit
the files.

## License

Robin is free software under the GNU General Public License, version 3 or any later version. See [LICENSE](LICENSE).
