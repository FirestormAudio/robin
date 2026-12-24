# Robin

[![CI](https://github.com/FirestormAudio/robin-build/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/FirestormAudio/robin-build/actions/workflows/ci.yml)

Robin is a build system for C++23 and C++26 modules, written in Rust and designed around Clang.

- **Modules without setup.** Robin scans your sources to find what they import, including `import std`. You never list
  modules or their order.
- **A shared cache.** Results are stored by content and shared by every checkout on the machine. A second checkout or a
  branch you have built before compiles nothing again.
- **Identical output.** The same sources give the same bytes, whichever folder they are built in.
- **Considerate of your machine.** Builds that run at the same time share one limit on cores and memory.
- **Fast when idle.** Checking 3,000 up-to-date sources takes less than a tenth of a second on a 32-core Linux machine.

## Requirements

- Clang 23.1 or newer, with `clang-scan-deps`, `llvm-ar` and `lld`
- Linux, macOS or Windows (on Windows, for cross-compiling only)
- Rust 1.97 or newer, to build Robin itself

## Installation

```sh
git clone https://github.com/FirestormAudio/robin-build
cargo install --path robin-build
```

## Getting started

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
flags = ["-std=c++23"]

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
which Git ignores. It removes those that no build has used for two weeks, and the outputs of targets that no longer
exist.

Robin starts nothing new after a failure. With `--keep-going`, or `-k`, it does all the work that does not depend on
what failed, and then shows every error.

## Tests

A test runs an executable, in the workspace's root folder. It fails if the program does not exit with 0, takes longer
than its timeout, or leaves other processes running:

```toml
[test.greet]
run = "hello"                    # an executable of the workspace
args = ["--check"]
env = { LANG = "C" }
labels = ["fast"]
timeout = 60                     # in seconds; the default is 300
output = "greet.txt"             # keep what it prints in .robin/out/<build>/greet.txt
```

`output` is optional. The file gets the standard output, without error messages, and is there only if the test has
passed.

If this computer cannot run the programs of a platform itself, the platform names an emulator that can. `robin test`
puts these words before each program. The first is a program on `PATH`, or a path in the workspace if it has a slash:

```toml
[platform.arm]
toolchain = "clang"
flags = ["--target=arm-linux-gnueabihf", "-std=c++23"]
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

```sh
robin test debug                 # build and run all tests with the build `debug`
robin test debug greet 'net*'    # those whose names contain `greet` or start with `net`
robin test debug --label fast --junit results.xml
robin test debug --keep-going    # if some do not build, run the others; those count as failed
```

## Unity batches

`unity = 8` in a library or preset compiles its C++ sources eight at a time, in their listed order. Module units and
sources with settings of their own under `files` are still compiled one by one.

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

## Targets for some builds only

A target can name the platforms, profiles and builds that have it. All others leave it out:

```toml
[library.neon_kernels]
only = ["arm"]
sources = ["neon/*.cpp"]
```

A test is there wherever its program is, and can have an `only` of its own. Nothing that a build has may depend on a
target that it does not have.

## Sanitizers

A profile can build with Clang's sanitizers:

```toml
[profile.checked]
sanitize = ["address", "undefined"]
sanitize_ignore = "sanitize.txt"              # optional: what they leave out, in Clang's format
flags = ["-g", "-fno-sanitize-recover=all"]   # stop at the first fault, so that its test fails
```

This checks your own code, and links the sanitizer's library into every program. Fetched code and the standard library's
modules are left out, since a fault there is seldom yours. For a sanitizer that needs to see everything, as `thread` does,
set `sanitize_all = true`. The profile's `flags` come later on the command line, so `-fno-sanitize=vptr` takes a single
check out again.

## Linking with another linker

If Robin builds the C++ code of a program that Cargo or another tool links, a link list says what that has to link:

```toml
[link_list.app]
deps = ["engine", "ui"]
```

`robin build release:app` builds these libraries and all they need, and writes `.robin/out/release/app.link.json`, with
the archives in their order. The file changes only if one of them does. [Link lists](docs/link-lists.md) describes it and
has an example for Cargo.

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

## Linking a library whole

A program or plugin gets only those objects of a library that something in it calls. `link_whole` gives it every object, for
libraries whose parts register themselves when the program starts:

```toml
[executable.synth]
sources = ["main.cpp"]
link_whole = ["effects"]
```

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

## Rules

A workspace can define target kinds of its own in [Starlark](https://github.com/bazelbuild/starlark). A rule can
generate sources and make libraries, executables, commands and tests. [Writing rules](docs/rules.md) describes how.

## Dependencies

Robin can fetch code from elsewhere, pinned by its contents:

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

Its targets can then be used like your own, and `{fmt}` stands for its folder. Robin fetches a dependency only when a
target you build may use it, and once for all checkouts. This needs `git` or `curl`.

For a repository with submodules, set `submodules = true`. If you change files in `.robin/fetch`, Robin puts them back
and says so.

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

`robin build --help` lists all the options.

### Editors

```sh
robin compdb debug                     # write compile_commands.json for every source in the build `debug`
robin compdb debug greet/greet.cppm    # replace only the commands of these sources
```

clangd, clang-tidy and similar tools read this file. Robin also builds the modules that the commands need, so that
`import` works, but links nothing. Run it again after you change a module's interface, to see the change in the sources
that import it. If some code does not compile, Robin says so, still writes the commands, and exits with 3. clangd and
clang-tidy have to be of the same version as the Clang of the build, or they cannot read its modules.

### For scripts

`robin query debug` prints the targets, sources, flags, included files, imports and tests of a build as JSON, without
compiling anything. [docs/query.md](docs/query.md) describes the format.

## Configuration

| Variable | Meaning | Default |
|---|---|---|
| `ROBIN_CORES` | Cores that all running builds share | All cores |
| `ROBIN_MEMORY` | Memory that all running builds share, such as `16G` | 75% of the machine's memory |
| `ROBIN_FETCH_TIMEOUT` | Seconds that a server may stay silent during a fetch | 60 |
| `ROBIN_CACHE_SIZE` | How large the cache may grow, such as `50G` | 20 GB |
| `ROBIN_CACHE` | The cache folder | `~/.cache/robin`, `~/Library/Caches/robin` or `%LOCALAPPDATA%\robin` |

On Linux, the cache follows `XDG_CACHE_HOME` if that is set. When a build ends with the cache above its limit, Robin
removes what was not used for the longest time, down to 80% of the limit. It keeps what running builds have used. You
can delete the folder whenever no build is running.

## Compatibility

Until version 1.0, a new minor version of Robin, such as 0.2, may change what a `robin.toml` or a rule means or no longer
accept it, and a patch version does not. The [changelog](CHANGELOG.md) names every such change and what to write instead.
A workspace can say which version it needs, so that an older Robin says so rather than misunderstand it:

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
- Changing a generated header recompiles every source that has the header's folder on its include path.

## Development

```sh
cargo test
```

The tests use the Clang in `/usr`. Set `ROBIN_TEST_LLVM` to use another. With `ROBIN_TEST_SMALL_STD=1` they take the small
standard library that they use on Windows.

## License

Robin is free software under the GNU General Public License, version 3 or any later version. See [LICENSE](LICENSE).
