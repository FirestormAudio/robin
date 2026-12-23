# Deluge's `base` libraries, built with Robin

This builds the nine libraries that `src/base/CMakeLists.txt` in
[DelugeFirmware](https://github.com/SynthstromAudible/DelugeFirmware) describes: `numeric`, `containers`, `text`,
`concurrency`, `site`, `log`, `profile`, `contract` and `notify`. The other two, `alloc` and `events`, are
Rust libraries, which [deluge-specs](../deluge-specs) builds.

```sh
python3 stage.py <deluge checkout> /tmp/base     # copies the sources and adds the Robin files
cd /tmp/base
robin build device-debug device-release host
```

`stage.py` only reads the checkout. It needs the checkout's own toolchain (`toolchain/current`), or another through
`--toolchain`. The `host` build uses the system's clang, or the one in `DELUGE_HOST_LLVM`; it must be 23.1 or newer.

- `overlay/` holds the manifests: the root's has the toolchains, platforms, profiles, options and builds.
- `robin_std.py` makes the sources of `import std` with Deluge's own two scripts.
- `check.py <deluge checkout> <scratch folder>` builds everything twice, in two folders, and compares the device builds
  with CMake's. It needs `build/compile_commands.json` in the checkout.

## Flags that differ from CMake's

`check.py` reads this table, and fails for any other difference.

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

The host build also differs from Deluge's test tree: `DELUGE_CONTRACT_RENDERER` is 0, because the renderer is a Rust
library, which this example leaves out.
