# `robin query`

`robin query <build> [target]...` prints what a build consists of, as one JSON document. It compiles nothing. It reads
the manifests, looks through the sources for includes and imports, and runs only the commands that generate sources,
headers or flags. Messages go to standard error. If anything is wrong, nothing is printed and the exit code is not 0.

With targets, the document has those and all the targets they depend on.

```sh
robin query debug | jq -r '.targets[].sources[].path'                 # every source
robin query debug | jq '.targets[].sources[] | select(.reads | index("src/config.h")) | .path'   # who reads a header
```

## The document

| Key | Value |
|---|---|
| `version` | `1`. It changes only if programs that read the document would have to change. New keys may appear without that |
| `build` | The build's name |
| `options` | The value of each option, with those of `--option`. That of a [list](manifest.md#options) is an array |
| `emulator` | The words to put before a program to run it, if the platform has an emulator |
| `targets` | An object with each target by its name |
| `tests` | An object with each test by its name. With targets on the command line, only the tests that run one of those in the document |

Paths are relative to the workspace, and those outside it are absolute. Paths in flags are as the compiler gets them,
which runs in the workspace's folder.

### Targets

| Key | Value |
|---|---|
| `kind` | `library`, `executable`, `plugin`, `cargo target` or `link list` |
| `folder` | The folder of its `robin.toml` |
| `deps` | The targets it lists |
| `variant_of` | For a variant, its original |
| `links` | For an executable, a plugin or a link list, all the libraries in it, each before those it needs |
| `outputs` | The files that `robin build` makes of it. A library without sources has none |
| `sources` | A list of its sources, without headers |

### Sources

| Key | Value |
|---|---|
| `path` | The source |
| `language` | `c++`, `c` or `assembly` |
| `flags` | All flags but those that name compiled modules and outputs. A source in a unity batch is described as if it were compiled by itself |
| `reads` | The files that a compile reads: the source, and every file it includes, directly or not |
| `provides` | The module or partition that it is the interface of, if it is one |
| `imports` | An object with each module it imports and that module's source. The files that the module's source reads are not in `reads` |

A source has to be compiled again when a file in `reads` changes, or one in the `reads` of a module that it imports,
directly or not.

### Tests

| Key | Value |
|---|---|
| `run` | The executable or tool that it runs |
| `args`, `env`, `labels`, `timeout` | As in `robin.toml` |
| `output` | The file for what it prints, if there is one |
| `folder` | The folder of its `robin.toml` |
