# Deluge's specs, built and run with Robin

This builds five folders of specs from
[DelugeFirmware](https://github.com/SynthstromAudible/DelugeFirmware) with the libraries they test, and runs them:
`effects`, `music`, `serialization`, `base/numeric/unsafe_math` and `base/alloc`. That is 69 specs. The last two folders
are only for Linux, as in Deluge's own build, so there are 67 on a Mac.

```sh
python3 stage.py <deluge checkout> /tmp/specs    # copies the sources and adds the Robin files
cd /tmp/specs
robin test specs                                 # on Linux
robin test specs-mac --exclude-label linux       # on a Mac with an ARM processor and macOS 26 or newer
```

`stage.py` only reads the checkout. It needs the checkout's own toolchain (`toolchain/current`), or another through
`--toolchain`. The specs are built with the system's clang, or the one in `DELUGE_HOST_LLVM`. Robin fetches CppSpec,
argparse, cxx-prettyprint, ETL, argon and SIMDe at fixed versions. Deluge's Rust code needs its nightly toolchain, which
rustup installs by itself.

- `overlay/` and `additions.toml` hold the manifests, besides those of [deluge-base](../deluge-base).
- `overlay/cppspec.star` is a rule that makes one program from a folder of specs, and one test for each spec.
- `check.py <deluge checkout> <scratch folder>` builds and runs everything, and compares the specs' names, what they say
  and all compile flags with CMake's. It needs CMake's build of the same commit, in `build/test-host` or where
  `--cmake` says, made with the same compiler. With `--flags-only`, that build only has to be configured, and what
  the specs say is not compared.

## Clang 23.1

Clang 23.1.7 does not finish evaluating some calls of a `consteval` function from a module, and leaves them to the
linker, which finds no such function. The names of `_f` in `src/base/site/text.cppm` run into this. `--plain-clang`
makes that function `constexpr` in the copied sources, which gives the same programs.

## On a Mac

- `src/serialization/value.cpp` reads a `double` with `std::from_chars`, which needs macOS 26.
- `third_party/clap/VERSION` is left out: Macs ignore case in file names and take it for the header `<version>`.
- `specs-mac` has `-ffp-contract=off`. Without it, `reverb_spec` fails: ARM processors multiply and add with one
  rounding, and the recorded results were rounded twice.

## Differences from CMake's build

CMake links the base and fixed DSP libraries into every spec program. Here a folder names those it uses. CMake also
precompiles CppSpec's headers.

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
| `-DIN_HARDWARE_DEBUG=1` | Robin | `effects` gets it from `dsp_fixed`, which CMake only links; `effects` does not read it |
| `@*.modmap` | CMake | The response file with the modules |
| `-Xclang -include` | CMake | The precompiled header of CppSpec |
| `-Xclang -include-pch` | CMake | As above |
| `-Xclang *cmake_pch.hxx*` | CMake | As above |
| `-Winvalid-pch` | CMake | As above |
| `-DIN_HARDWARE_DEBUG=1` | CMake | From the DSP library in every program, whose specs do not read it |
| `-DDELUGE_CONTRACT_AUDIT=1` | CMake | From the base libraries in every program; `alloc` uses none |
| `-DDELUGE_CONTRACT_HOST=1` | CMake | As above |
| `-DDELUGE_SITE_DEVICE_RECORDS=0` | CMake | As above |
| `-DDELUGE_LOG_FLOOR=0` | CMake | As above, for `alloc` and `unsafe_math` |
| `-I src` | CMake | As above, for `alloc` |
| `-isystem fetch/argon/include` | CMake | From the DSP library in every program |
| `-isystem fetch/etl/include` | CMake | No source of these includes ETL |
| `-isystem third_party` | CMake | No source of these includes anything from it |
| `-isystem third_party/clap` | CMake | `plugin` gives it to those that use it |
| `-DCMAKE_INTDIR=*` | CMake | Nothing reads it |
| `-fcolor-diagnostics` | CMake | Changes messages only |
| `-g` | CMake | The later `-ggdb3` replaces it |
