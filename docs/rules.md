# Writing rules

A rule is a kind of target that a workspace defines itself. It is a function, written in
[Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md), that turns the attributes in a `robin.toml` into
generated files, libraries, executables, commands, tests and products.

## An example

This rule makes one program out of a folder of checks, and one test for each of them:

```python
# rules/checks.star
def _checks(ctx):
    names = [path.split("/")[-1].removesuffix("_check.cpp") for path in ctx.attrs.sources]
    lines = ["#include <cstring>"]
    lines += ["int " + name + "();" for name in names]
    lines.append("int main(int, char** argv) {")
    lines += ["\tif (!std::strcmp(argv[1], \"" + name + "\")) return " + name + "();" for name in names]
    lines += ["\treturn 1;", "}", ""]

    main = ctx.write("main.cpp", "\n".join(lines))
    ctx.executable(ctx.name, sources = [main] + ctx.attrs.sources, deps = ctx.attrs.deps)
    for name in names:
        ctx.test(name, run = ctx.name, args = [name])

checks = rule(
    implementation = _checks,
    attrs = {
        "sources": attr.sources(),
        "deps": attr.targets(default = []),
    },
    must_be_claimed = ["**/*_check.cpp"],
)
```

The `robin.toml` in the workspace's root names the file, above all its tables. Any `robin.toml` of the workspace can
then use the rule like a kind of target:

```toml
# robin.toml
rules = ["rules/checks.star"]
```

```toml
# math/robin.toml
[checks.math_checks]
sources = ["*_check.cpp"]
deps = ["math"]
```

## `rule(implementation, attrs = {}, must_be_claimed = [])`

Defines a rule. Its name is that of the variable it is assigned to.

- `implementation` is a function that takes one argument, `ctx`.
- `attrs` has the rule's attributes.
- `must_be_claimed` has patterns of files. It is an error if a file in the workspace matches one and is not a source of
  any target.

## Attributes

| Attribute | In `robin.toml` | In `ctx.attrs` |
|---|---|---|
| `attr.text()` | A string | The string |
| `attr.list()` | A list of strings | The list |
| `attr.source()` | A path or pattern of one file | Its path |
| `attr.sources()` | A list of paths and patterns | The files' paths |
| `attr.folders()` | A list of folders | Their paths |
| `attr.targets()` | A list of targets | The list |
| `attr.option()` | The name of an option that has `values` | A struct with its `name` and `values` |

An attribute without a `default`, as in `attr.list(default = [])`, must be given.

Paths and patterns in a `robin.toml` start from its own folder. **All paths that a rule gets or gives start from the
workspace's root.**

## `ctx`

| | |
|---|---|
| `ctx.name` | The target's name |
| `ctx.folder` | The folder of its `robin.toml` |
| `ctx.attrs` | Its attributes |
| `ctx.write(name, text)` | Generates a file and returns its path |
| `ctx.run(name, run, outputs, inputs = [], depfile = None)` | Declares a command and returns the folder of its outputs |
| `ctx.library(name, ...)` | Makes a library |
| `ctx.executable(name, ...)` | Makes an executable |
| `ctx.test(name, ...)` | Makes a test |
| `ctx.product(name, ...)` | Makes a product |

Name every file that a command reads in `inputs`, or in a depfile that it writes. Robin runs the command again only if
one of those changes, or a file that `run` itself names. A folder in `run` does not count: list its files, as in `inputs
= ["data/**"]`. `robin build --check-inputs` tells you what is missing.

The last four take the [settings](manifest.md#targets) that a `robin.toml` has for the same kind of target. For
libraries and executables that includes `when`:

```python
ctx.library(ctx.name, sources = ctx.attrs.sources, when = {"release": {"defines": ["FAST"]}})
```

A target that a rule makes can have any name that is still free. Nothing exists under `ctx.name` unless the rule makes
it.

## Limits

- Rules cannot read files, run programs or see the environment or the time. To use a file's contents, declare a command
  with `ctx.run`; Robin runs it when it is needed.
- `load("other.star", "name")` takes a name from another rule file. The path starts from the folder of the file that has
  the `load`.
- Each rule file, and each target that a rule makes, may take 5 million steps, where a step is a call or a round of a
  loop, and 20 seconds. All of them together may use 1 GB of memory. Robin stops what goes beyond that and fails the
  build.
- Dependencies that Robin fetches cannot use rules.
