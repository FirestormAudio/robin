# Link lists

A link list is a target for a program that another tool links, such as Cargo. It takes `deps`, `link_deps`,
`link_whole`, `link_flags`, `system_libs`, `only` and `when`, which mean the same as for an executable:

```toml
[link_list.app]
deps = ["engine", "ui"]
link_whole = ["plugins"]
```

`robin build <build>:app` builds the libraries and all they need, and writes `.robin/out/<build>/app.link.json`. It
writes that file only if its contents change, which they do whenever an archive changes. A tool that goes by the file's
time does nothing after a build that changed nothing.

The files that the list names never change. A build that fails, or another one at the same time, leaves the list and all
it names as they were. Once no list names such a file any more, it stays
for at least an hour, for a tool that still links by the list as it was. The next build after that removes it.
Files that no build has used for two weeks go too.

On Linux, the archives of libraries are thin: they hold the symbols and the paths of the objects, not the objects. That
way, a change to one source of a large library adds one object, not another copy of them all. Linkers read such an
archive like any other, but only where it is, and `ar x` does not. `ar t` prints the objects' paths. For an
archive that holds its objects, name the library itself to `robin build`, which puts one in `.robin/out/<build>`.

## The file

| Key | Value |
|---|---|
| `version` | `1`. It changes only if programs that read the file would have to change. New keys may appear without that, so ignore those you do not know |
| `name`, `build` | The names of the target and the build |
| `platform`, `profile` | Those of the build |
| `options` | The value of every option: a text, or a list of texts |
| `compiler` | The path of `clang++` or `g++`, relative to the workspace or absolute. With Clang, `llvm-ar` is beside it |
| `archiver` | The path of `gcc-ar`. Only for builds with GCC |
| `archives` | A list of the archives, each before those it needs |
| `objects` | A list of objects to link besides, which have the code of `import std` |
| `files` | A list of the files that `link_flags` name, such as linker scripts, each with its `path` and `hash` |
| `link_flags` | The platform's, the profile's and the libraries' `link_flags`, as the compiler gets them |
| `system_libs` | The system's libraries that the code needs, without the `lib` and the ending |

An archive has these keys, and an object has the `path` and the `hash`:

| Key | Value |
|---|---|
| `target` | The library's name |
| `kind` | `library`, or `cargo target` for one that Cargo built |
| `path` | The file, relative to the workspace. Its name is `lib<target>.a`, in a folder named by its contents |
| `thin` | `true` if the archive only names its objects, which stay beside it in `.robin/link`. The key is missing if not |
| `whole` | Whether to link every object in it, also those that nothing calls |
| `hash` | It changes with the file's contents |

## With Cargo

A [product](manifest.md#products) runs Cargo with a list that is up to date. This one is for a package in the folder
`server`:

```toml
# robin.toml
[tool.sh]
find = ["sh"]

# server/robin.toml
[product.server]
run = ["{sh}", "server/build.sh", "{out}", "{jobs}"]
env.APP_LIST = "{app}"
outputs = ["server"]
only = ["release"]
```

```sh
# server/build.sh
set -e
cargo build --release --manifest-path server/Cargo.toml --target-dir server/target --jobs "$2"
cp server/target/release/server "$1"
```

`only` keeps it to one build. Several that run at once would share the folder `server/target`, and one of them could
copy the program of another.

The package's build script links the program with what the list names. It uses the crate `serde_json`:

```rust
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let file = std::env::var("APP_LIST").expect("run `robin build release:server`");
    println!("cargo:rerun-if-env-changed=APP_LIST");
    println!("cargo:rerun-if-changed={file}");
    let list: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(list["version"], 1);

    let link = |arg: &str| println!("cargo:rustc-link-arg={arg}");
    let path = |entry: &serde_json::Value| root.join(entry["path"].as_str().unwrap()).display().to_string();
    list["objects"].as_array().unwrap().iter().for_each(|object| link(&path(object)));
    for archive in list["archives"].as_array().unwrap() {
        if archive["whole"] == true {
            link("-Wl,--whole-archive");
        }
        link(&path(archive));
        if archive["whole"] == true {
            link("-Wl,--no-whole-archive");
        }
    }
    for flag in list["link_flags"].as_array().unwrap() {
        link(flag.as_str().unwrap()); // paths in them are relative to the workspace
    }
    for library in list["system_libs"].as_array().unwrap() {
        link(&format!("-l{}", library.as_str().unwrap()));
    }
    link("-lstdc++");
}
```

If the C++ code calls the Rust code too, put the archives between `-Wl,--start-group` and `-Wl,--end-group`.
