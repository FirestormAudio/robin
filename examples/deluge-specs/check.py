"""Builds and runs Deluge's specs with Robin and compares them with CMake's.

Usage: check.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>] [--commit <name>]
                [--cmake <build folder> | --no-cmake] [--flags-only] [--plain-clang]
"""

import argparse
import collections
import fnmatch
import importlib.util
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

from stage import SPECS, stage

HERE = Path(__file__).resolve().parent
MAC = sys.platform == "darwin"
BUILD = "specs-mac" if MAC else "specs"
# What of CMake's is in the specs: its base, DSP and other libraries, and those they come with.
TARGETS = re.compile(
    r"CMakeFiles/((?:alloc|base_unsafe_math|effects|music|serialization)_specs|c\+\+spec|argon_module"
    r"|deluge_(?:base_\w+|dsp_\w+|effects|music|serialization|spec_main|test_dsp_closure|ui_gfx_oled))\.dir/Debug/"
)


def base_check():
    """The check.py of the base libraries, for how it reads flags."""
    sys.path.append(str(HERE.parent / "deluge-base"))
    spec = importlib.util.spec_from_file_location("base_check", HERE.parent / "deluge-base/check.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BASE = base_check()
need = BASE.need


def robin_name(path):
    path = re.sub(r"\.robin/gen/[0-9a-f]+/overlay", "std_overlay", path)
    path = re.sub(r"\.robin/gen/[0-9a-f]+", "generated", path)
    path = path.replace(".robin/fetch/", "fetch/").replace(".robin/tc/host/root", "clang")
    return os.path.normpath(path) if "/" in path else path


def cmake_name(tree, build):
    names = {"cppspec": "cppspec", "cxx-prettyprint": "prettyprint"}

    def rename(path):
        path = path.replace(f"{build}/std_module/", "generated/").replace(f"{build}/std_overlay", "std_overlay")
        path = path.replace(f"{build}/libs/serialization/generated", "generated")
        path = re.sub(rf"{re.escape(str(build))}/_deps/([\w-]+)-src", lambda m: f"fetch/{names.get(m[1], m[1])}", path)
        path = path.replace(f"{tree}/", "")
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
    if re.search(r"/main\.cpp$|_specs_main\.cpp$", str(path)):
        return "main of " + " ".join(sorted(re.findall(r"^int (\w+)\(int, char\*\*\);", path.read_text(), re.M)))
    return name(source)


def cmake_commands(tree, build):
    """{source: flags} of the Debug configuration."""
    name = cmake_name(tree, build)
    found = {}
    for entry in json.loads((build / "compile_commands.json").read_text()):
        if TARGETS.search(entry["command"]):
            args = shlex.split(entry["command"])[1:]
            found[unit(tree, entry["file"], name)] = BASE.flags_of(args, name)
    return found


def robin_commands(root, said):
    found = {}
    for line in said.splitlines():
        if re.match(r"\S*clang\+\+ .* -c ", line):
            # Robin prints arguments as they are, and only defines have quotes.
            args = shlex.split(line.replace('"', '\\"'))[1:]
            source = args[args.index("-c") + 1]
            if not re.search(r"\.robin/gen/[0-9a-f]+/std\.", source):  # `import std` itself, which has no counterpart
                found[unit(root, source, robin_name)] = BASE.flags_of(args, robin_name)
    return found


def allowed():
    """The README's table: patterns of flags only Robin passes, and only CMake."""
    rows = re.findall(r"^\| `(.+?)` \| (Robin|CMake) \|", (HERE / "README.md").read_text(), re.MULTILINE)
    return {who: [flag for flag, w in rows if w == who] for who in ("Robin", "CMake")}


def compare_flags(ours, theirs):
    need(set(ours) <= set(theirs), f"only Robin compiles {sorted(set(ours) - set(theirs))}")
    only, used, unknown = allowed(), set(), collections.defaultdict(list)
    for source, flags in ours.items():
        for who, mine, other in (("Robin", flags, theirs[source]), ("CMake", theirs[source], flags)):
            for flag in set(mine) - set(other):
                pattern = next((p for p in only[who] if fnmatch.fnmatchcase(flag, p)), None)
                if pattern:
                    used.add((who, pattern))
                else:
                    unknown[who, flag].append(source)
    lines = [f"  only {who} passes `{flag}`: {len(of)} sources, such as {of[0]}" for (who, flag), of in unknown.items()]
    need(not unknown, "differences that the README does not list:\n" + "\n".join(sorted(lines)))
    stale = {(who, p) for who in only for p in only[who]} - used
    need(not stale, f"the README lists differences that are none: {sorted(stale)}")
    batches = sum(source.startswith("batch") for source in ours)
    print(f"{len(ours)} compiles, {batches} of them batches, have CMake's flags, but for the README's {len(used)}")


def cmake_tests(build):
    """{name: command} of the Debug configuration."""
    found = {}
    for folder in SPECS:
        text = (build / "unit" / folder / "CTestTestfile.cmake").read_text()
        for line in re.findall(r"^\s*add_test\((.*)\)$", text, re.MULTILINE):
            name, *command = shlex.split(line)
            if "/Debug/" in command[0]:
                found[name] = command
    return found


def said_by(command, folder):
    """Whether a spec passes, and what it says but for its times."""
    done = subprocess.run(command, cwd=folder, capture_output=True, text=True, timeout=300)
    return done.returncode, re.sub(r"\d+(\.\d+)? ?(ms|s|us|seconds)\b", "<time>", done.stdout)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--robin", default=HERE.parents[1] / "target/release/robin")
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default="HEAD", help="the Deluge commit to build")
    parser.add_argument("--cmake", type=Path, help="CMake's build of the same commit (default: build/test-host)")
    parser.add_argument("--no-cmake", action="store_true", help="only build and run the specs")
    parser.add_argument("--flags-only", action="store_true", help="CMake's build is only configured: compare no output")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    options = parser.parse_args()
    scratch = options.scratch.resolve() / "robin-deluge-specs"
    shutil.rmtree(scratch, ignore_errors=True)
    root = scratch / "checkout"
    stage(options.deluge.resolve(), root, options.toolchain, options.commit, options.plain_clang)

    results = scratch / "results.xml"
    command = [str(options.robin), "test", BUILD, "-C", str(root), "-v", "--junit", str(results)]
    if MAC:
        command += ["--exclude-label", "linux"]
    environment = {**os.environ, "ROBIN_CACHE": str(scratch / "cache")}
    done = subprocess.run(command, env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if done.returncode != 0 and results.exists():
        for case in ElementTree.parse(results).getroot().iter("testcase"):
            if case.find("failure") is not None:
                print(f"{case.get('name')} failed:", *case.itertext(), sep="\n")
    need(done.returncode == 0, f"robin test:\n{done.stdout[-8000:]}")
    cases = ElementTree.parse(results).getroot().iter("testcase")
    ours = {case.get("name"): case.find("failure") is None for case in cases}
    need(len(ours) == (67 if MAC else 69) and all(ours.values()), f"{len(ours)} specs: {ours}")
    print(f"{len(ours)} specs pass")

    if not options.no_cmake:
        build = (options.cmake or options.deluge / "build/test-host").resolve()
        home = re.search(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.*)$", (build / "CMakeCache.txt").read_text(), re.MULTILINE)
        tree = Path(home[1]).parents[2]
        compare_flags(robin_commands(root, done.stdout), cmake_commands(tree, build))
        theirs = cmake_tests(build)
        need(set(ours) == set(theirs), f"only one has {sorted(set(ours) ^ set(theirs))}")
        for name, command in () if options.flags_only else theirs.items():
            program = root / ".robin/out" / BUILD / Path(command[0]).name
            mine, other = said_by([str(program), *command[1:]], root), said_by(command, build)
            need(mine == other, f"{name} says something else:\n--- Robin's\n{mine}\n--- CMake's\n{other}")
        if not options.flags_only:
            print(f"{len(theirs)} specs say what CMake's do")
    print("all checks passed")


if __name__ == "__main__":
    main()
