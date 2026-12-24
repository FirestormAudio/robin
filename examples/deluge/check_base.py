"""Builds Deluge's base libraries in two folders and checks the result against CMake's.

Usage: check_base.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>] [--builds <names>]
                [--no-cmake] [--commit <name>]
"""

import fnmatch
import json
import os
import re
import shutil
import subprocess

import common
from common import flags_of, need
from stage import stage

LIBRARIES = ["concurrency", "containers", "contract", "log", "notify", "numeric", "profile", "site", "text"]
# Robin's name for a build, and CMake's.
CONFIGURATIONS = {"device-debug": "Debug", "device-release": "Release"}


def robin_name(path):
    path = re.sub(r"\.robin/gen/[0-9a-f]+/overlay", "std_overlay", path)
    path = re.sub(r"\.robin/gen/[0-9a-f]+/", "", path)
    return path.replace(".robin/tc/device/runtimes", "runtimes")


def cmake_name(deluge):
    def rename(path):
        path = path.replace("\\", "/").replace(f"{deluge}/build/std_module/", "")
        path = re.sub(r"[^=]*/llvm-runtimes", "runtimes", path)
        if path.startswith(f"{deluge}/"):
            path = os.path.normpath(path.removeprefix(f"{deluge}/")).removeprefix("build/")
        return path

    return rename


def cmake_commands(deluge):
    """{(configuration, library): {source: flags}}"""
    found = {}
    rename = cmake_name(deluge)
    for entry in json.loads((deluge / "build/compile_commands.json").read_text()):
        target = re.search(r"CMakeFiles/deluge_base_(\w+)\.dir/(\w+)/", entry.get("output", ""))
        if target and target[1] in LIBRARIES:
            source = os.path.relpath(entry["file"], deluge).replace("\\", "/")
            args = entry["command"].replace('\\"', '"').split()[1:]
            found.setdefault((target[2], target[1]), {})[source] = flags_of(args, rename)
    return found


def main():
    parser = common.arguments(__doc__)
    parser.add_argument("--builds", nargs="+", default=["device-debug", "device-release", "host"])
    parser.add_argument("--no-cmake", action="store_true", help="skip the comparison with compile_commands.json")
    options = parser.parse_args()
    deluge = options.deluge.resolve()
    scratch = options.scratch.resolve() / "robin-deluge-base"
    shutil.rmtree(scratch, ignore_errors=True)
    first, second = scratch / "first", scratch / "second checkout"
    for place in (first, second):
        stage(deluge, place, options.toolchain, options.commit)
    environment = {**os.environ, "ROBIN_CACHE": str(scratch / "cache")}

    def build(place, *args):
        report = scratch / "report.json"
        command = [str(options.robin), "build", "-C", str(place), "--report", str(report), *args]
        done = subprocess.run(command, env=environment, capture_output=True, text=True, encoding="utf-8")
        need(done.returncode == 0, f"{' '.join(args)} in {place}:\n{done.stderr[-4000:]}")
        return json.loads(report.read_text()), done.stderr

    def wanted(name):
        return [f"{name}:{library}" for library in LIBRARIES]

    def outputs(place):
        out = place / ".robin/out"
        return {p.relative_to(out).as_posix(): p.read_bytes() for p in out.rglob("*") if p.is_file()}

    # All builds succeed.
    commands = {}
    for name in options.builds:
        report, said = build(first, *wanted(name), "-v")
        print(f"{name}: {report['units']} sources, {len(report['ran'])} actions, {report['ms']} ms")
        lines = [line.split()[1:] for line in said.splitlines() if re.match(r"\S*clang\+\+(\.exe)? .* -c ", line)]
        commands[name] = {args[args.index("-c") + 1]: args for args in lines}
    built = outputs(first)
    need(set(built) == {f"{b}/lib{lib}.a" for b in options.builds for lib in LIBRARIES}, f"built {sorted(built)}")

    # A second checkout runs nothing, and gets the same files.
    report, _ = build(second, *(target for name in options.builds for target in wanted(name)))
    need(not report["ran"] and not report["scans"], f"the second checkout ran {report['ran']}, {report['scans']} scans")
    need(outputs(second) == built, "the second checkout's outputs differ")
    print(f"second checkout: nothing run, {report['ms']} ms")

    # No result refers to a checkout. (The cache's `actions` may: they also record where a toolchain is.)
    looked = 0
    for folder in (scratch / "cache/v1/cas", scratch / "cache/v1/scans", first / ".robin/out", first / ".robin/bmi", first / ".robin/gen"):
        for path in (p for p in folder.rglob("*") if p.is_file()):
            data = path.read_bytes()
            for word in (scratch.name.encode(), str(deluge).encode()):
                need(word not in data, f"{path} contains {word.decode()}")
            looked += 1
    need(looked > 100, f"only {looked} files were searched for paths")
    print(f"no checkout path in {looked} files")

    # The device builds compile what CMake does, with the same flags but for the README's.
    if not options.no_cmake:
        cmake = cmake_commands(deluge)
        only, needed = common.allowed(["For the device"])
        used = set()
        compared = 0
        for name in (b for b in options.builds if b in CONFIGURATIONS):
            theirs = {s: f for lib in LIBRARIES for s, f in cmake[CONFIGURATIONS[name], lib].items()}
            need(set(commands[name]) == set(theirs), f"{name} differs in {sorted(set(commands[name]) ^ set(theirs))}")
            for library in LIBRARIES:
                members = subprocess.run(
                    [str(first / "toolchain/atfe/bin/llvm-ar"), "t", str(first / f".robin/out/{name}/lib{library}.a")],
                    capture_output=True, text=True, check=True,
                ).stdout.split()
                expected = [s.replace("/", "__") + ".o" for s in cmake[CONFIGURATIONS[name], library]]
                need(sorted(members) == sorted(expected), f"{name}: lib{library}.a holds {members}")
            for source, args in commands[name].items():
                ours, other_flags = flags_of(args, robin_name), theirs[source]
                for who, mine, other in (("Robin", ours, other_flags), ("CMake", other_flags, ours)):
                    for flag in set(mine) - set(other):
                        pattern = next((p for p in only[who] if fnmatch.fnmatchcase(flag, p)), None)
                        need(pattern, f"{name}: {source}: only {who} passes `{flag}`")
                        used.add((who, pattern))
                # A later -W flag overrides an earlier one, so their order counts too.
                order = [[f for f in dict.fromkeys(side) if f.startswith("-W")] for side in (ours, other_flags)]
                need(order[0] == order[1], f"{name}: {source}: warnings in another order: {order}")
                compared += 1
        stale = needed - used
        need(not stale, f"the README lists differences that are none: {sorted(stale)}")
        print(f"{compared} compiles have CMake's flags, but for the README's {len(used)}")
    print("all checks passed")


if __name__ == "__main__":
    main()
