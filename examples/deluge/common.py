"""What the check scripts share: staging, running Robin, and comparing flags with those of CMake's build."""

import argparse
import collections
import fnmatch
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

from stage import COMMIT, HERE, stage

ROBIN = HERE.parents[1] / "target/release" / ("robin.exe" if sys.platform == "win32" else "robin")
# These fail with Clang 23.1.7, as the README says.
FAIL_WITH_PLAIN_CLANG = {"low_pass_ladder_spec", "send_and_volume_kernel_spec", "shelf_pair_spec"}
# Flags whose value is the next argument.
WITH_VALUE = {"-isystem", "-I", "-include", "-Xclang", "-resource-dir", "-x", "-o", "-c", "-MT", "-MF"}
# About where the results go, not what they are.
OUTPUTS = {"-o", "-c", "-MD", "-MT", "-MF"}
# What CMake compiles besides: its precompiled headers, and the modules it compiles again for some of their users.
OTHERS = re.compile(r"CMakeFiles/([^/]*@synth_\d+|__cmake_cxx_std_\d+)\.dir/|cmake_pch\.hxx\.cxx( |$)")


def need(condition, message):
    if not condition:
        sys.exit(f"FAILED: {message}")


def arguments(doc):
    """A parser with what all these scripts take."""
    parser = argparse.ArgumentParser(description=doc.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--robin", type=Path, default=ROBIN)
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default=COMMIT, help="the Deluge commit to build")
    return parser


def add_host_arguments(parser):
    """Those of the scripts that build for a computer."""
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    note = "keep Robin's cache in this folder; flags are then compared without what is batched"
    parser.add_argument("--cache", type=Path, help=note)


class Workspace:
    """A fresh copy of Deluge in the scratch folder, and Robin to build it with."""

    def __init__(self, options, name, settings=None):
        self.scratch = options.scratch.resolve() / f"robin-deluge-{name}"
        self.program = options.robin.resolve()
        cache = (options.cache or self.scratch / "cache").resolve()
        self.environment = {**os.environ, "ROBIN_CACHE": str(cache), **(settings or {})}
        shutil.rmtree(self.scratch, ignore_errors=True)
        self.root = self.scratch / "checkout"
        stage(options.deluge.resolve(), self.root, options.toolchain, options.commit, options.plain_clang)

    def robin(self, *args, apart=True):
        """Runs Robin. Its errors come with the rest of what it says, unless they are to be `apart`."""
        errors = subprocess.PIPE if apart else subprocess.STDOUT
        command = [str(self.program), *args, "-C", str(self.root)]
        # A test says why it failed in whatever bytes it likes.
        return subprocess.run(
            command, env=self.environment, stdout=subprocess.PIPE, stderr=errors, text=True, errors="replace"
        )


def configured(build, depth):
    """The checkout that CMake's build in the folder `build` is of. The folder it builds is `depth` levels down."""
    home = re.search(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.*)$", (build / "CMakeCache.txt").read_text(), re.MULTILINE)
    return Path(home[1]).parents[depth - 1]


def flags_of(args, rename):
    """A command's flags, each as one string, with paths renamed so that both builds' can be compared."""
    flags, args = [], iter(args)
    for arg in args:
        name, value = arg, None
        for option in WITH_VALUE:
            if arg == option:
                value = next(args)
            elif option in ("-isystem", "-I", "-include") and arg.startswith(option):
                name, value = option, arg.removeprefix(option)
        if name in OUTPUTS:
            continue
        value = rename(value) if value is not None else None
        flags.append(rename(name) if value is None else f"{name} {value}")
    return flags


def robin_name(path):
    path = re.sub(r"\.robin/gen/[0-9a-f]+/overlay", "std_overlay", path)
    path = re.sub(r"\.robin/gen/[0-9a-f]+", "generated", path)
    path = path.replace(".robin/fetch/", "fetch/").replace(".robin/tc/host/root", "clang")
    return os.path.normpath(path) if "/" in path else path


def cmake_name(tree, build):
    names = {"cppspec": "cppspec", "cxx-prettyprint": "prettyprint"}

    def rename(path):
        path = path.replace(f"{build}/std_module/", "generated/").replace(f"{build}/std_overlay", "std_overlay")
        path = re.sub(rf"{re.escape(str(build))}/(libs/)?serialization/generated", "generated", path)
        path = path.replace(f"{build}/scenes_spec/entries.cpp", "generated/entries.cpp")
        path = path.replace(f"{tree}/src/deluge/gui/l10n/g_", "generated/g_")
        path = re.sub(rf"{re.escape(str(build))}/_deps/([\w-]+)-src", lambda m: f"fetch/{names.get(m[1], m[1])}", path)
        path = path.replace(f"{build}/app/CMakeFiles/deluge_app.dir", ".robin/out/objects")
        path = path.replace(f"{build}/got", ".robin/out/got").replace(f"{build}/", "cmake/")
        path = path.replace(f"{tree}/", "").replace(f'"{tree}"', '"."')
        # A folder, or a define that names one.
        name, quote, value = path.partition('="')
        if quote:
            return f'{name}="{os.path.normpath(value[:-1])}"'
        return os.path.normpath(path) if "/" in path else path

    return rename


def unit(root, source, name):
    """What names a source in both builds: its path, or for a generated one, what it is made of."""
    path = root / source
    if re.search(r"_unity_\d+\.cpp$|/unity_\d+_cxx\.cxx$", str(path)):
        return "batch of " + " ".join(name(p) for p in re.findall(r'#include "(.*)"', path.read_text()))
    if str(path).endswith("main.cpp") and "constexpr SpecEntry" in path.read_text():
        return "main of " + " ".join(sorted(re.findall(r"^int (\w+)\(int, char\*\*\);", path.read_text(), re.M)))
    return name(source)


def cmake_commands(tree, build, unused=()):
    """{source: the sets of flags it is compiled with}, of the Debug configuration where there are several.

    Without what belongs to the targets `unused`.
    """
    unused = tuple(f"CMakeFiles/{name}.dir/" for name in unused)
    name = cmake_name(tree, build)
    found = collections.defaultdict(set)
    for entry in json.loads((build / "compile_commands.json").read_text()):
        if ("CMAKE_INTDIR" not in entry["command"] or "/Debug/" in entry["command"]) and not (
            OTHERS.search(entry["command"]) or any(name in entry["command"] for name in unused)
        ):
            args = shlex.split(entry["command"])[1:]
            found[unit(tree, entry["file"], name)].add(frozenset(flags_of(args, name)))
    return found


def robin_commands(root, said):
    found = collections.defaultdict(set)
    for line in said.splitlines():
        if re.match(r"\S*clang\+\+ .* -c ", line):
            # Robin prints arguments as they are, and only defines have quotes.
            args = shlex.split(line.replace('"', '\\"'))[1:]
            source = args[args.index("-c") + 1]
            if not re.search(r"\.robin/gen/[0-9a-f]+/std\.", source):  # `import std` itself, which has no counterpart
                found[unit(root, source, robin_name)].add(frozenset(flags_of(args, robin_name)))
    return found


def queried_commands(root, build, targets, run):
    """As `robin_commands`, but from `robin query`, which knows the flags of what is in the cache too.

    It names each source by itself, whatever batch it is in.
    """
    done = run("query", build, *targets)
    need(done.returncode == 0, f"robin query:\n{done.stderr[-8000:]}")
    found = collections.defaultdict(set)
    for target in json.loads(done.stdout)["targets"].values():
        for source in target["sources"]:
            found[unit(root, source["path"], robin_name)].add(frozenset(flags_of(source["flags"], robin_name)))
    return found


def without_batches(commands):
    """`commands`, with each batch's sources by themselves."""
    found = collections.defaultdict(set)
    for name, flags in commands.items():
        for source in name.removeprefix("batch of ").split() if name.startswith("batch of ") else [name]:
            found[source] |= flags
    return found


def compare_generated(root, tree, build):
    """Flags do not tell what is in a generated file. The programs' lists of specs are part of the sources' names."""
    pairs = {
        "serialization/release_version.h": build / "serialization/generated/serialization/release_version.h",
        "g_english.cpp": tree / "src/deluge/gui/l10n/g_english.cpp",
    }
    for name, theirs in pairs.items():
        if not theirs.exists():
            theirs = build / "libs/serialization/generated" / name
        ours = [path for path in root.glob(f".robin/gen/*/{name}")]
        need(len(ours) <= 1, f"there are several {name}")
        need(not ours or ours[0].read_text() == theirs.read_text(), f"{name} is not the same as CMake's")


def tables(headings):
    """The rows of the README's tables of flags under `headings`, for each: [(the flag's pattern, who passes it)]."""
    sections = {text.splitlines()[0]: text for text in (HERE / "README.md").read_text().split("\n### ")[1:]}
    need(set(headings) <= sections.keys(), f"the README has not all of {headings}")
    return [re.findall(r"^\| `(.+?)` \| (Robin|CMake) \|", sections[name], re.MULTILINE) for name in headings]


def allowed(headings):
    """Patterns of flags only Robin passes, and only CMake; and those that must occur, which are the last table's."""
    found = tables(headings)
    needed = {(who, flag) for flag, who in found[-1]}
    return {who: [flag for table in found for flag, w in table if w == who] for who in ("Robin", "CMake")}, needed


def compare_flags(ours, theirs, headings, queried=False):
    """Fails for a difference that the README has in none of its tables for a computer and under `headings`.

    `queried`: whether `ours` are those of `robin query`, which do not tell what is batched or is about modules."""
    if queried:
        theirs = without_batches(theirs)
    need(ours, "there are no sources to compare")
    need(set(ours) == set(theirs), f"only one compiles {sorted(set(ours) ^ set(theirs))}")
    only, needed = allowed(["For a computer", *headings])
    used, unknown = set(), collections.defaultdict(list)

    def matching(who, flag):
        return next((pattern for pattern in only[who] if fnmatch.fnmatchcase(flag, pattern)), None)

    def differences(mine, other):
        """[(who, flag, the README's pattern for it)] of the flags that only one of the two has."""
        both = (("Robin", mine - other), ("CMake", other - mine))
        return [(who, flag, matching(who, flag)) for who, flags in both for flag in flags]

    for source in ours:
        # Several programs may compile a source, each in its own way. Each way must be the other build's too.
        pairs = [[(mine, other) for other in theirs[source]] for mine in ours[source]]
        pairs += [[(mine, other) for mine in ours[source]] for other in theirs[source]]
        for choices in pairs:
            found = min((differences(*pair) for pair in choices), key=lambda d: (sum(not p for _, _, p in d), len(d)))
            for who, flag, pattern in found:
                if pattern:
                    used.add((who, pattern))
                else:
                    unknown[who, flag].append(source)
    lines = [f"  only {who} passes `{flag}`: {len(of)} times, as for {of[0]}" for (who, flag), of in unknown.items()]
    need(not unknown, "differences that the README does not list:\n" + "\n".join(sorted(lines)))
    stale = set() if queried else needed - used
    need(not stale, f"the README lists differences that are none: {sorted(stale)}")
    batches = sum(source.startswith("batch") for source in ours)
    print(f"{len(ours)} sources, {batches} of them batches, have CMake's flags, but for the README's {len(used)}")
