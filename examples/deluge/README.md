# Deluge, built with Robin

This builds most of [DelugeFirmware](https://github.com/SynthstromAudible/DelugeFirmware) with Robin and compares it
with Deluge's own CMake build: the nine C++ libraries of `src/base` for the device, and for a computer the tests, the
whole app and the plugins. The firmware image itself is not among them.

```sh
python3 stage.py <deluge checkout> /tmp/deluge    # copies the sources and adds the Robin files
cd /tmp/deluge
robin list                                        # the builds there are
robin build device-debug:text device-release:text # a library for the device
robin test specs                                  # the tests, on Linux
robin test specs-mac                              # on a Mac with an ARM processor and macOS 26 or newer
robin test specs-arm                              # on Linux, for the device's processor
```

`stage.py` only reads the checkout. It takes the commit in `versions.env`, or another with `--commit`. It needs the
checkout's own toolchain (`toolchain/current`), or another through `--toolchain`. What is for a computer is built with
the system's clang, or the one in `DELUGE_HOST_LLVM`, which must be 23.1 or newer. Robin fetches CppSpec, argparse,
cxx-prettyprint, ETL, argon and SIMDe at fixed versions. Deluge's Rust code needs its nightly toolchain, which rustup
installs by itself.

- `overlay/` has the files that Deluge lacks. The `robin.toml` in its root has the toolchains, platforms, profiles,
  options and builds, and those in the folders below have the targets.
- `overlay/cppspec.star` is a rule that makes one program from a folder of specs, and one test for each spec. If two
  programs have a spec of the same name, one of the two tests is called `<program>.<spec>`. A program can have some
  specs for the host or the device's processor alone.
- `overlay/l10n.star` is a rule for the UI's strings, which a script of Deluge's generates.
- `overlay/robin_std.py` makes the sources of `import std` with Deluge's own two scripts.
- `patches/` has the changes to Deluge's own files. `stage.py` stops if one no longer fits.

Each script takes a Deluge checkout and a scratch folder, and compares its build with CMake's:

| Script | What it builds | Where it looks for CMake's build |
|---|---|---|
| `check_base.py` | The base libraries for the device and a computer, twice, in two folders | `build` |
| `check_specs.py` | The tests, which it runs | `build/test-host` |
| `check_specs.py --arm` | The tests for the device's processor | `build/test-arm` |
| `check_app.py` | [The app](#the-app-on-a-computer), with which it runs Deluge's own gates | `build/host-app` |
| `check_clap.py` | [The plugins](#the-plugins), which it loads | Where `--cmake` says |
| `check_sanitized.py` | The tests [with sanitizers](#with-sanitizers), which it runs | |

CMake's build has to be of the same commit and made with the same compiler. It only has to be configured, but for
`check_specs.py`, which also compares what the tests say. `--flags-only` leaves that out.

## The tests

These are Deluge's unit specs and a few other programs, with all the libraries they test. On Linux that is 863 tests.
Deluge's own build leaves some folders out on a Mac, and so does this, with one more. That makes 561.

## For the device's processor

`specs-arm` has 522 tests and runs them in an emulator. It needs `qemu-arm`, `llvm-objdump` and the GCC cross compiler
`arm-linux-gnueabihf-gcc`, for its C and C++ libraries in `/usr/arm-linux-gnueabihf`. Two of the tests read the
instructions of compiled code. For those, Robin links the code into one object file, which the script gets.

The records that the device writes to its log have a build of their own:

```sh
robin test log-round-trip-arm log_round_trip_device
```

## The app on a computer

`host-app` is the whole app with the scenarios that Deluge tests it with, and `host-app-arm` the same for the device's
processor. Cargo links them with the simulator, from the [link list](../../docs/link-lists.md) that Robin writes:

```sh
robin build host-app:host_app
DELUGE_HOSTAPP_LINK_LIST=$PWD/.robin/out/host-app/host_app.link.json cargo build -p golden_vt_render --profile harness
```

`patches/link-list.patch` has Deluge's build script for that take a link list if there is one, and CMake's build if not.

`check_app.py` builds it, compares the sources and flags with CMake's in
`build/host-app`, links the simulator, and runs Deluge's own gates with it. Among them is the one that plays 479 presets
and compares what they sound like with the recorded results. `--build` takes another of these builds:

| Build | What it is | What the script does with it |
|---|---|---|
| `host-app` | The app | Runs the gates of every pull request |
| `host-app-arm` | The app for the device's processor | Runs its gates in an emulator |
| `host-app-asan` | With AddressSanitizer and UndefinedBehaviorSanitizer | Runs its gates |
| `host-app-cov` | Measures which code runs | Runs one scenario and reads what it reached |
| `host-app-tsan` | With ThreadSanitizer | Only builds it: linking it needs a Rust standard library built the same way |

With sanitizers, two gates fail, with CMake's build as with Robin's:

- `app-asan-preset-load`: the scenario `preset_load` reads a clip that has been freed.
- `app-asan-ui-scenes-spec`: `src/deluge/model/clip/instrument_clip.cpp:996` counts a note of probability 0 in the
  element before an array's first.

## With sanitizers

```sh
robin test specs-ubsan    # UndefinedBehaviorSanitizer
robin test specs-asan     # AddressSanitizer
robin test stress         # ThreadSanitizer, for the few tests with threads
robin build specs-asan:memmove_fuzz
```

`check_sanitized.py` runs these. CMake's build with UndefinedBehaviorSanitizer has 297
tests, which all pass here. The others are only in Robin's, and CMake has no specs with AddressSanitizer. Some of those
fail, since they find this in Deluge's code or in the specs themselves:

| Where | What | Tests |
|---|---|---|
| `src/project/document.cpp:227` | Converts an infinite tempo to an integer | Seven that load a document |
| `src/deluge/bench/raw_ops.h:128` | A stand-in for a device instruction doubles too large a number | `dsp_diff_O0`, `dsp_diff_O2` |
| `src/base/log/host_sink.cpp:87` | Reads a record that is gone by then | `base_profile_spec` |
| `src/deluge/storage/file_reader.cpp:188` | A file's contents are never freed | `song_preview_decode_spec` |
| `tests/support/mocks/mock_slicer_env.cpp:166` | As above, for the environment it stands in for | `slicer_preview_spec` |
| the spec itself | As above | `retire_list_spec` |
| the spec itself | Reads a temporary object that is gone | `bench_runner_spec` |
| the spec itself | Frees aligned memory as if it were not | `delay_arena_spec` |
| the spec itself | Gives `memcpy` a null pointer | `notices_spec` |
| the spec itself | Takes a small buffer for a larger object | `shell_host_ui_buttons_spec` |

AddressSanitizer's build leaves out the checks for alignment, shifts and `vptr`, as Deluge's does for the app.

## The plugins

```sh
robin build clap:deluge-float clap:deluge-fx    # .robin/out/clap/deluge-float.clap and deluge-fx.clap
```

`check_clap.py` builds both, loads them and asks what they offer. With `--cmake`, it
compares their flags with those of CMake's build of `tools/clap`. That one needs
`-DCMAKE_CXX_STDLIB_MODULES_JSON=<build folder>/std_module/modules.json`, which its CMake file does not set.

## Clang 23.1

Clang 23.1.7 does not finish evaluating some calls of a `consteval` function from a module, and leaves them to the
linker, which finds no such function. The names of `_f` in `src/base/site/text.cppm` run into this. `--plain-clang`
makes that function `constexpr` in the copied sources, which gives the same programs.

With Ubuntu's cross compiler, two more things keep the app for the device's processor from compiling, with CMake too for
the first. `--plain-clang` changes both in the copied sources:

- `src/ui/scenes/bind/ports/card_actions.h` uses `uint8_t`, but imports only `std`, which has `std::uint8_t`.
- `param_display_spec.cpp` includes `<list>` after Deluge's headers, which Clang takes for a wrong redefinition.

On Linux, `low_pass_ladder_spec`, `send_and_volume_kernel_spec` and `shelf_pair_spec` fail with it at `-Og`. They pass
without optimisation, and at `-Og` with Clang 24. With `--plain-clang`, `check_specs.py` reports these three but does
not count them as errors.

## On a Mac

- `src/serialization/value.cpp` reads a `double` with `std::from_chars`, which needs macOS 26.
- `tests/unit/harness/snapshot_tools_spec.cpp` uses `mkdtemp`, which a Mac has in `<unistd.h>`. The copied source gets
  that include.
- `slicer_preview_spec` is left out. Its `mock_slicer_env.cpp` defines functions by the names that a compiler gives them
  on Linux. A Mac puts an underscore before each, and its standard library's types have other names.
- `bench_runner_spec` fails. It reads a temporary object that is gone by then, whose memory a Mac has used again.
- `fault_pattern_spec` fails. It needs a stack below 4 GiB, as the device's is, and arranges that only on Linux.
- `third_party/clap/VERSION` is left out: Macs ignore case in file names and take it for the header `<version>`.
- `specs-mac` has `-ffp-contract=off`. Without it, `reverb_spec` fails: ARM processors multiply and add with one
  rounding, and the recorded results were rounded twice.

## Differences from CMake's build

One of CMake's tests is left out: `layer_rules` checks the CMake files themselves.

CMake precompiles CppSpec's headers. It also gives some headers to every target, where Robin's manifests list them for
those that use them.

The scripts read these tables, and fail for any other difference in the flags.

### For a computer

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
| `-include list` | Robin | For the float specs: `<list>` comes first there, as in that precompiled header |
| `-DCMAKE_INTDIR=*` | CMake | Nothing reads it |
| `-fcolor-diagnostics` | CMake | Changes messages only |
| `-g` | CMake | The later `-ggdb3` replaces it |

### For the device's processor

| Flag | Who passes it | Why |
|---|---|---|
| `-static` | CMake | Only when compiling, where it means the same as `-fno-pie` |
| `-fno-pie` | Robin | As above |
| `--target=arm-linux-gnueabihf` | Robin | For assembly, CMake writes it as two arguments |
| `-target` | CMake | As above |
| `arm-linux-gnueabihf` | CMake | As above |
| `-x assembler` | Robin | CMake runs the preprocessor on `.s` files too, which have nothing for it |
| `-x assembler-with-cpp` | CMake | As above |
| `-Wno-unused-command-line-argument` | Robin | Only for assembly, which has no use for many flags |
| `-DDELUGE_LOG_FLOOR=0` | Robin | The rule for specs lists the library `log`, which CMake does here only for those that use it |
| `-isystem fetch/etl/include` | Robin | As above, for `etl` |
| `-std=gnu++26` | Robin | One standard for all, so that they can share `import std`. CMake builds CppSpec and argon with an older one |
| `-std=gnu++23` | CMake | As above |
| `-isystem std_overlay` | Robin | As above: what Deluge adds to the standard library for C++26 |
| `-include generated/prelude.h` | Robin | As above |

### For the app

CMake gives these folders to every target. Robin's manifests list them for those that use them.

| Flag | Who passes it | Why |
|---|---|---|
| `-I include` | CMake | It gives this to everything |
| `-I src/base/*/include` | CMake | As above |
| `-I src/storage/*/include` | CMake | As above |
| `-I src/platform/host/include` | CMake | There is no such folder |
| `-I cmake/app` | CMake | It has no headers |

### For the app with SIMDe

| Flag | Who passes it | Why |
|---|---|---|
| `-I src/platform/host/compat` | CMake | It gives this to everything, for `<arm_neon.h>` by SIMDe |
| `-I fetch/simde` | CMake | As above |
| `-I fetch/simde/simde` | CMake | As above |

### For the plugins

| Flag | Who passes it | Why |
|---|---|---|
| `-Ddeluge_*_EXPORTS` | CMake | Nothing reads it |
| `-std=gnu++26` | Robin | All modules have the same standard. Here, CMake builds argon's with an older one |
| `-std=gnu++23` | CMake | As above |
| `-isystem std_overlay` | Robin | As above: what Deluge adds to the standard library for C++26 |
| `-include generated/prelude.h` | Robin | As above |

### For the device

| Flag | Who passes it | Why |
|---|---|---|
| `--no-default-config` | Robin | The user's clang configuration must not change the result |
| `-resource-dir *` | Robin | Clang's own headers, by a path that is the same in every checkout |
| `-Xclang -fmodule-file-home-is-cwd` | Robin | Keeps absolute paths out of BMIs |
| `-no-canonical-prefixes` | Robin | Clang names the libraries beside it by a path that is the same in every checkout |
| `-fdebug-compilation-dir=.` | Robin | Keeps absolute paths out of debug information |
| `-isystem runtimes/share/libc++/v1` | Robin | Holds the `std/*.inc` files; CMake gives it to the `std` modules only |
| `-fmodule-file=*` | Robin | CMake passes these in a response file |
| `-fmodule-output=*` | Robin | As above |
| `-x c++-module` | Robin | As above |
| `-fmodules-reduced-bmi` | Robin | Clang's default, spelled out |
| `@*.modmap` | CMake | That response file |
| `-isystem third_party` | CMake | `base` includes nothing from it |
| `-isystem third_party/clap` | CMake | `base` includes nothing from it |
| `-DCMAKE_INTDIR=*` | CMake | Nothing reads it |
| `-fmacro-prefix-map=*` | CMake | Robin compiles with relative paths, so there is no prefix to remove |
| `-fcolor-diagnostics` | CMake | Changes messages only |
| `-fansi-escape-codes` | CMake | Changes messages only |
| `-fmessage-length=0` | CMake | Changes messages only |
| `-fdiagnostics-parseable-fixits` | CMake | Changes messages only |
| `-g` | CMake | The later `-ggdb3` replaces it |
