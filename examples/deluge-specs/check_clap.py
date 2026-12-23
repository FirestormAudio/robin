"""Builds Deluge's CLAP plugins with Robin, compares their flags with CMake's, and loads them.

Usage: check_clap.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>]
                     [--commit <name>] [--plain-clang] [--cmake <build folder>]
                     [--cache <folder>]
"""

import argparse
import ctypes
import os
import re
import shutil
import subprocess
from pathlib import Path

import check
from check import HERE, need
from stage import stage

PLUGINS = ["deluge-float", "deluge-fx"]
# Libraries that CMake compiles and no plugin links.
UNUSED = ["deluge_dsp_float_fma"]


class Entry(ctypes.Structure):
    """`clap_plugin_entry` of CLAP's entry.h."""

    _fields_ = [
        ("version", ctypes.c_uint32 * 3),
        ("init", ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_char_p)),
        ("deinit", ctypes.CFUNCTYPE(None)),
        ("get_factory", ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_char_p)),
    ]


class Factory(ctypes.Structure):
    """The start of `clap_plugin_factory` of CLAP's plugin-factory.h."""

    _fields_ = [("count", ctypes.CFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p))]


def plugins_in(path):
    """How many plugins the file offers, once it is loaded as a host does it."""
    entry = Entry.in_dll(ctypes.CDLL(str(path)), "clap_entry")
    need(entry.version[0] == 1 and entry.init(str(path).encode()), f"{path.name} does not start")
    factory = entry.get_factory(b"clap.plugin-factory")
    need(factory, f"{path.name} has no factory")
    count = ctypes.cast(factory, ctypes.POINTER(Factory)).contents.count(factory)
    entry.deinit()
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--robin", type=Path, default=HERE.parents[1] / "target/release/robin")
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default="HEAD", help="the Deluge commit to build")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    parser.add_argument("--cmake", type=Path, help="compare the flags with this build, which need only be configured")
    parser.add_argument("--cache", type=Path, help=check.CACHE_HELP)
    options = parser.parse_args()
    scratch = options.scratch.resolve() / "robin-deluge-clap"
    shutil.rmtree(scratch, ignore_errors=True)
    root = scratch / "checkout"
    stage(options.deluge.resolve(), root, options.toolchain, options.commit, options.plain_clang)

    environment = {**os.environ, "ROBIN_CACHE": str((options.cache or scratch / "cache").resolve())}

    def robin(*args):
        command = [str(options.robin.resolve()), *args, "-C", str(root)]
        return subprocess.run(command, env=environment, capture_output=True, text=True, errors="replace")

    done = robin("build", *(f"clap:{name}" for name in PLUGINS), "-v")
    need(done.returncode == 0, f"robin build:\n{(done.stdout + done.stderr)[-8000:]}")
    if options.cmake:
        build = options.cmake.resolve()
        home = re.search(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.*)$", (build / "CMakeCache.txt").read_text(), re.MULTILINE)
        tree = Path(home[1]).parents[1]
        theirs = check.cmake_commands(tree, build, UNUSED)
        if options.cache:
            ours, theirs = check.queried_commands(root, "clap", PLUGINS, robin), check.without_batches(theirs)
        else:
            ours = check.robin_commands(root, done.stdout + done.stderr)
        # CMake's has more libraries than the plugins need.
        need(ours.keys() <= theirs.keys(), f"only Robin compiles {sorted(ours.keys() - theirs.keys())}")
        check.compare_flags(ours, {s: theirs[s] for s in ours}, ["For the plugins"], bool(options.cache))
    for name in PLUGINS:
        count = plugins_in(root / ".robin/out/clap" / f"{name}.clap")
        need(count > 0, f"{name}.clap offers no plugins")
        print(f"{name}.clap loads and offers {count}")
    print("all checks passed")


if __name__ == "__main__":
    main()
