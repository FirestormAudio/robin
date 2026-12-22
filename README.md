# Robin

A build system for C++23 and C++26 modules. Clang 23.1 or newer only.

Robin scans each source, works out which modules it needs in which form, and builds each of those once per set of flags
that matters. Results are kept by content in a cache that all your checkouts share, so a second checkout, another
branch, or going back to an old version compiles nothing twice.

```sh
robin build debug                      # everything in the build `debug`
robin build debug:text release         # one library of one build, and all of another
robin build debug --option log=trace   # an option, for this run only
```

## What it can do so far

Milestone 1 is the engine: libraries, `import std`, commands that generate files, and archives. It does not link
programs, compile C, assembly or Rust, or run Starlark rules yet.

- **Nothing to do, 3,000 sources:** about 50 ms (Linux, 32 cores; `cargo test --release --test noop -- --ignored`).
- **Memory and cores** are shared by every Robin you run: all cores, and 75% of memory. `ROBIN_CORES` and
  `ROBIN_MEMORY` (such as `16G`) change that.
- **The cache** is `~/.cache/robin`, `~/Library/Caches/robin` or `%LOCALAPPDATA%\robin`; `ROBIN_CACHE` moves it. It is
  never trimmed yet. It is always safe to delete while no build runs.
- **Generated headers:** changing one recompiles every source whose flags name its folder, not only those that read it.

## Tests

`cargo test` needs clang 23.1 or newer in `/usr`, or in the folder `ROBIN_TEST_LLVM` names.

## License

GPL version 3 or, at your option, any later version. See `LICENSE`.
