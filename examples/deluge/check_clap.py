"""Builds Deluge's CLAP plugins with Robin, compares their flags with CMake's, and loads them.

Usage: check_clap.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>]
                     [--commit <name>] [--plain-clang] [--cmake <build folder>]
                     [--cache <folder>]
"""

import ctypes
from pathlib import Path

import common
from common import need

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
    parser = common.arguments(__doc__)
    parser.add_argument("--cmake", type=Path, help="compare the flags with this build, which need only be configured")
    common.add_host_arguments(parser)
    options = parser.parse_args()
    space = common.Workspace(options, "clap")
    root, robin = space.root, space.robin

    done = robin("build", *(f"clap:{name}" for name in PLUGINS), "-v")
    need(done.returncode == 0, f"robin build:\n{(done.stdout + done.stderr)[-8000:]}")
    if options.cmake:
        build = options.cmake.resolve()
        tree = common.configured(build, 2)
        theirs = common.cmake_commands(tree, build, UNUSED)
        if options.cache:
            ours, theirs = common.queried_commands(root, "clap", PLUGINS, robin), common.without_batches(theirs)
        else:
            ours = common.robin_commands(root, done.stdout + done.stderr)
        # CMake's has more libraries than the plugins need.
        need(ours.keys() <= theirs.keys(), f"only Robin compiles {sorted(ours.keys() - theirs.keys())}")
        common.compare_flags(ours, {s: theirs[s] for s in ours}, ["For the plugins"], bool(options.cache))
    for name in PLUGINS:
        count = plugins_in(root / ".robin/out/clap" / f"{name}.clap")
        need(count > 0, f"{name}.clap offers no plugins")
        print(f"{name}.clap loads and offers {count}")
    print("all checks passed")


if __name__ == "__main__":
    main()
