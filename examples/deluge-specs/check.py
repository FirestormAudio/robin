"""Builds and runs Deluge's host tests with Robin and compares them with CMake's.

Usage: check.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>] [--commit <name>]
                [--cmake <build folder> | --no-cmake] [--flags-only] [--plain-clang]
                [--cache <folder>]
"""

import argparse
import collections
import concurrent.futures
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

from stage import stage

HERE = Path(__file__).resolve().parent
MAC = sys.platform == "darwin"
BUILD = "specs-mac" if MAC else "specs"
TESTS = 562 if MAC else 863
# These fail with Clang 23.1.7, as the README says.
FAIL_WITH_PLAIN_CLANG = {"low_pass_ladder_spec", "send_and_volume_kernel_spec", "shelf_pair_spec"}
# What CMake compiles besides: its precompiled headers, the modules it compiles again for some of their users, and a
# library that only Cargo's tests link.
OTHERS = re.compile(
    r"CMakeFiles/([^/]*@synth_\d+|__cmake_cxx_std_\d+|region_fill_differential_cc)\.dir/|cmake_pch\.hxx\.cxx( |$)"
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
        path = path.replace(f"{tree}/src/deluge/gui/l10n/g_", "generated/g_")
        path = re.sub(rf"{re.escape(str(build))}/_deps/([\w-]+)-src", lambda m: f"fetch/{names.get(m[1], m[1])}", path)
        path = path.replace(f"{build}/got", ".robin/out/got").replace(f"{tree}/", "").replace(f'"{tree}"', '"."')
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


def cmake_commands(tree, build):
    """{source: the sets of flags it is compiled with} of the Debug configuration."""
    name = cmake_name(tree, build)
    found = collections.defaultdict(set)
    for entry in json.loads((build / "compile_commands.json").read_text()):
        if "/Debug/" in entry["command"] and not OTHERS.search(entry["command"]):
            args = shlex.split(entry["command"])[1:]
            found[unit(tree, entry["file"], name)].add(frozenset(BASE.flags_of(args, name)))
    return found


def robin_commands(root, said):
    found = collections.defaultdict(set)
    for line in said.splitlines():
        if re.match(r"\S*clang\+\+ .* -c ", line):
            # Robin prints arguments as they are, and only defines have quotes.
            args = shlex.split(line.replace('"', '\\"'))[1:]
            source = args[args.index("-c") + 1]
            if not re.search(r"\.robin/gen/[0-9a-f]+/std\.", source):  # `import std` itself, which has no counterpart
                found[unit(root, source, robin_name)].add(frozenset(BASE.flags_of(args, robin_name)))
    return found


def allowed():
    """The README's table: patterns of flags only Robin passes, and only CMake."""
    rows = re.findall(r"^\| `(.+?)` \| (Robin|CMake) \|", (HERE / "README.md").read_text(), re.MULTILINE)
    return {who: [flag for flag, w in rows if w == who] for who in ("Robin", "CMake")}


def compare_flags(ours, theirs):
    need(set(ours) == set(theirs), f"only one compiles {sorted(set(ours) ^ set(theirs))}")
    only, used, unknown = allowed(), set(), collections.defaultdict(list)

    def differences(mine, other):
        """[(who, flag, the README's pattern for it)] of the flags that only one of the two has."""
        both = (("Robin", mine - other), ("CMake", other - mine))
        matching = {who: lambda f, who=who: next((p for p in only[who] if fnmatch.fnmatchcase(f, p)), None) for who in only}
        return [(who, flag, matching[who](flag)) for who, flags in both for flag in flags]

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
    lines = [f"  only {who} passes `{flag}`: {len(of)} times, such as for {of[0]}" for (who, flag), of in unknown.items()]
    need(not unknown, "differences that the README does not list:\n" + "\n".join(sorted(lines)))
    stale = {(who, p) for who in only for p in only[who]} - used
    need(not stale, f"the README lists differences that are none: {sorted(stale)}")
    batches = sum(source.startswith("batch") for source in ours)
    print(f"{len(ours)} sources, {batches} of them batches, have CMake's flags, but for the README's {len(used)}")


def cmake_tests(build, only_names):
    """[(name, command)] of the Debug configuration, but for the test of CMake's own files."""
    listed = subprocess.run(
        ["ctest", "-C", "Debug", "--show-only=json-v1"], cwd=build, capture_output=True, check=True, text=True
    )
    found = []
    for test in json.loads(listed.stdout)["tests"]:
        # Without a program, it is one that was never built.
        command = test.get("command", [])
        need(command or only_names, f"CMake has not built the program of {test['name']}")
        # Those that write a file go through a script.
        program = next((arg.removeprefix("-DPROGRAM=") for arg in command if arg.startswith("-DPROGRAM=")), None)
        if test["name"] != "layer_rules":
            found.append((test["name"], [program] if program else command))
    return found


def said_by(command, folder):
    """Whether a test passes, and what it says but for its times."""
    done = subprocess.run(command, cwd=folder, capture_output=True, text=True, timeout=600)
    return done.returncode, re.sub(r"\d+(\.\d+)? ?(ms|s|us|seconds)\b", "<time>", done.stdout)


def compare_test(root, tree, build, name, command):
    """How a test says something else than CMake's does, if it does."""
    program = root / ".robin/out" / BUILD / Path(command[0]).name
    args = [arg.replace(f"{tree}/", "") for arg in command[1:]]
    mine, other = said_by([str(program), *args], root), said_by(command, build)
    # A spec may name the checkout.
    other = other[0], other[1].replace(f"{tree}/", "").replace(str(tree), ".")
    return None if mine == other else f"{name} says something else:\n--- Robin's\n{mine}\n--- CMake's\n{other}"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--robin", default=HERE.parents[1] / "target/release/robin")
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default="HEAD", help="the Deluge commit to build")
    parser.add_argument("--cmake", type=Path, help="CMake's build of the same commit (default: build/test-host)")
    parser.add_argument("--no-cmake", action="store_true", help="only build and run the tests")
    parser.add_argument("--flags-only", action="store_true", help="CMake's build is only configured: compare no output")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    parser.add_argument("--cache", type=Path, help="keep Robin's cache in this folder; only with --no-cmake")
    options = parser.parse_args()
    # The flags are those of the commands that ran.
    if options.cache and not options.no_cmake:
        parser.error("--cache needs --no-cmake")
    cache = options.cache.resolve() if options.cache else options.scratch.resolve() / "robin-deluge-specs/cache"
    scratch = options.scratch.resolve() / "robin-deluge-specs"
    shutil.rmtree(scratch, ignore_errors=True)
    root = scratch / "checkout"
    stage(options.deluge.resolve(), root, options.toolchain, options.commit, options.plain_clang)

    def readable(text):
        """The lines of `text` but for the commands."""
        return [line[:1000] for line in text.splitlines() if not re.match(r"\S*clang\+\+ ", line)]

    def robin(*args, apart=False):
        command = [str(options.robin), *args, "-C", str(root), "-v"]
        environment = {**os.environ, "ROBIN_CACHE": str(cache)}
        # A test says why it failed in whatever bytes it likes.
        errors = subprocess.PIPE if apart else subprocess.STDOUT
        return subprocess.run(
            command, env=environment, stdout=subprocess.PIPE, stderr=errors, text=True, errors="replace"
        )

    results = scratch / "results.xml"
    done = robin("test", BUILD, "--junit", str(results), "--exclude-label", "linux" if MAC else "mac")
    if done.returncode != 0 and results.exists():
        for case in ElementTree.parse(results).getroot().iter("testcase"):
            if case.find("failure") is not None:
                print(f"{case.get('name')} failed:", *case.itertext(), sep="\n")
    if not results.exists():
        # The build failed, at the first thing that is wrong. Another go, for all the programs of these tests, names
        # the rest.
        said = readable(done.stdout)[-100:]
        asked = robin("query", BUILD, apart=True)
        if asked.returncode == 0:
            about = json.loads(asked.stdout)
            skipped = "linux" if MAC else "mac"
            runs = {test["run"] for test in about["tests"].values() if skipped not in test["labels"]}
            programs = sorted(runs & about["targets"].keys())
            said += ["", "with --keep-going:"]
            said += readable(robin("build", "--keep-going", *(f"{BUILD}:{name}" for name in programs)).stdout)[-300:]
        else:
            # There are sources that cannot be scanned. This goes on after those.
            said += ["", "robin compdb:"]
            said += readable(robin("compdb", BUILD).stdout)[-300:]
        need(False, "robin test:\n" + "\n".join(said))
    cases = ElementTree.parse(results).getroot().iter("testcase")
    ours = {case.get("name"): case.find("failure") is None for case in cases}
    failed = {name for name, passed in ours.items() if not passed}
    unknown = failed - (FAIL_WITH_PLAIN_CLANG if options.plain_clang else set())
    need(len(ours) == TESTS and not unknown, f"{len(ours)} tests ran, and these failed: {sorted(unknown)}")
    need(done.returncode == 0 or failed, f"robin test:\n{done.stdout[-8000:]}")
    print(f"{len(ours) - len(failed)} tests pass" + (f", known to fail: {sorted(failed)}" if failed else ""))
    # No test runs these.
    rest = robin("build", *(f"{BUILD}:{name}" for name in ("schema_lock", "StarfieldPreview", "RainfallPreview")))
    need(rest.returncode == 0, f"robin build:\n{rest.stdout[-8000:]}")

    if not options.no_cmake:
        build = (options.cmake or options.deluge / "build/test-host").resolve()
        home = re.search(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.*)$", (build / "CMakeCache.txt").read_text(), re.MULTILINE)
        tree = Path(home[1]).parents[2]
        compare_flags(robin_commands(root, done.stdout + rest.stdout), cmake_commands(tree, build))
        theirs = cmake_tests(build, options.flags_only)
        # Where two programs have a spec of one name, CMake has two tests of that name.
        names = collections.Counter(name.split(".")[-1] for name in ours)
        listed = collections.Counter(name for name, _ in theirs)
        differ = (names - listed) | (listed - names)
        need(not differ, f"only one has {sorted(differ)}")
        if not options.flags_only:
            programs = [(name, command) for name, command in theirs if name != "layers"]
            with concurrent.futures.ThreadPoolExecutor(os.cpu_count() // 4 or 1) as pool:
                found = pool.map(lambda test: compare_test(root, tree, build, *test), programs)
                wrong = [text for text in found if text]
            need(not wrong, "\n".join(text[:4000] for text in wrong))
            print(f"{len(programs)} tests say what CMake's do")
    print("all checks passed")


if __name__ == "__main__":
    main()
