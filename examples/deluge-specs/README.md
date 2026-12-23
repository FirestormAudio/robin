# Deluge's host tests, built and run with Robin

This builds the host tests of [DelugeFirmware](https://github.com/SynthstromAudible/DelugeFirmware), which are its unit
specs and a few other programs, with all the libraries they test. On Linux that is 863 tests. Deluge's own build leaves
some folders out on a Mac, and so does this, with one more. That makes 561.

```sh
python3 stage.py <deluge checkout> /tmp/specs    # copies the sources and adds the Robin files
cd /tmp/specs
robin test specs --exclude-label mac             # on Linux
robin test specs-mac --exclude-label linux       # on a Mac with an ARM processor and macOS 26 or newer
```

`stage.py` only reads the checkout. It needs the checkout's own toolchain (`toolchain/current`), or another through
`--toolchain`. The specs are built with the system's clang, or the one in `DELUGE_HOST_LLVM`. Robin fetches CppSpec,
argparse, cxx-prettyprint, ETL, argon and SIMDe at fixed versions. Deluge's Rust code needs its nightly toolchain, which
rustup installs by itself.

- `overlay/` and `additions.toml` hold the manifests, besides those of [deluge-base](../deluge-base).
- `overlay/cppspec.star` is a rule that makes one program from a folder of specs, and one test for each spec. If two
  programs have a spec of the same name, one of the two tests is called `<program>.<spec>`.
- `overlay/l10n.star` is a rule for the UI's strings, which a script of Deluge's generates.
- `check.py <deluge checkout> <scratch folder>` builds and runs everything, and compares the tests' names, what they say
  and all compile flags with CMake's. It needs CMake's build of the same commit, in `build/test-host` or where
  `--cmake` says, made with the same compiler. With `--flags-only`, that build only has to be configured, and what
  the specs say is not compared.

## Clang 23.1

Clang 23.1.7 does not finish evaluating some calls of a `consteval` function from a module, and leaves them to the
linker, which finds no such function. The names of `_f` in `src/base/site/text.cppm` run into this. `--plain-clang`
makes that function `constexpr` in the copied sources, which gives the same programs.

On Linux, `low_pass_ladder_spec`, `send_and_volume_kernel_spec` and `shelf_pair_spec` fail with it at `-Og`. They pass
without optimisation, and at `-Og` with Clang 24. With `--plain-clang`, `check.py` reports these three but does not count
them as errors.

## On a Mac

- `src/serialization/value.cpp` reads a `double` with `std::from_chars`, which needs macOS 26.
- `tests/unit/harness/snapshot_tools_spec.cpp` uses `mkdtemp`, which a Mac has in `<unistd.h>`. The copied source gets
  that include.
- `slicer_preview_spec` is left out. Its `mock_slicer_env.cpp` defines functions by the names that a compiler gives them
  on Linux. A Mac puts an underscore before each, and its standard library's types have other names.
- `third_party/clap/VERSION` is left out: Macs ignore case in file names and take it for the header `<version>`.
- `specs-mac` has `-ffp-contract=off`. Without it, `reverb_spec` fails: ARM processors multiply and add with one
  rounding, and the recorded results were rounded twice.

## Differences from CMake's build

One of CMake's tests is left out: `layer_rules` checks the CMake files themselves. The specs that Deluge builds only for
its device are not built here either.

CMake precompiles CppSpec's headers. It also gives some headers to every target, where Robin's manifests list them for
those that use them.

`check.py` reads this table, and fails for any other difference in the flags.

| Flag | Who passes it | Why |
|---|---|---|
| `--no-default-config` | Robin | The user's clang configuration must not change the result |
| `-resource-dir *` | Robin | Clang's own headers, by a path that is the same in every checkout |
| `-Xclang -fmodule-file-home-is-cwd` | Robin | Keeps absolute paths out of BMIs |
| `-no-canonical-prefixes` | Robin | Clang names the libraries beside it by a path that is the same in every checkout |
| `-fdebug-compilation-dir=.` | Robin | Keeps absolute paths out of debug information |
| `-isystem clang/share/libc++/v1` | Robin | For a Mac's `import std`; elsewhere there is no such folder |
| `-fmodule-file=*` | Robin | CMake passes these in a response file |
| `-fmodule-output=*` | Robin | As above |
| `-x c++-module` | Robin | As above |
| `-fmodules-reduced-bmi` | Robin | Clang's default, spelled out |
| `-I .` | Robin | A batch names its sources from the root |
| `-x c` | Robin | CMake runs `clang` for C, and Robin `clang++` |
| `-DIN_HARDWARE_DEBUG=1` | Robin | `effects` gets it from `dsp_fixed`, which CMake only links; `effects` does not read it |
| `-I generated` | CMake | `synth` and `dsp_float` get it from a library they only link, and do not use it |
| `-isystem fetch/etl/include` | CMake | It gives this to everything. Here, those that use it list `etl` |
| `-isystem third_party` | CMake | As above, for `third_party` |
| `-isystem third_party/clap` | CMake | As above |
| `@*.modmap` | CMake | The response file with the modules |
| `-Xclang -include` | CMake | The precompiled header of CppSpec |
| `-Xclang -include-pch` | CMake | As above |
| `-Xclang *cmake_pch.hxx*` | CMake | As above |
| `-Winvalid-pch` | CMake | As above |
| `-DCMAKE_INTDIR=*` | CMake | Nothing reads it |
| `-fcolor-diagnostics` | CMake | Changes messages only |
| `-g` | CMake | The later `-ggdb3` replaces it |
