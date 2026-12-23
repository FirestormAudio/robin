"""Makes a folder that builds and tests Deluge's specs with Robin. Only reads the Deluge checkout.

Usage: stage.py <deluge checkout> <new folder> [--toolchain <folder with atfe/ and llvm-runtimes/>] [--commit <name>]
                [--plain-clang]
"""

import argparse
import importlib.util
import shutil
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPECS = ["base/alloc", "base/numeric/unsafe_math", "effects", "music", "serialization"]
WANTED = [
    "src",
    "third_party/clap/clap",  # not its VERSION, which a Mac takes for the header <version>
    *(f"tests/unit/{folder}" for folder in SPECS),
    "tests/unit/base/numeric/divide_spec.cpp",  # which the one in unsafe_math includes
    "tests/unit/dsp/*.h",
    "tests/unit/plugin/*.h",
    "tests/support",
    # A spec parses every JSON file in it.
    "tests/golden/*.json",
    # Cargo wants to see every package of a workspace.
    ".cargo",
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
    "tests/component/differential",
    "tests/harness/golden_vt_render",
    "tests/trees/host/rust",
    "tools/deluge-events",
]


def base():
    """The stage.py of the base libraries, which this adds to."""
    spec = importlib.util.spec_from_file_location("base_stage", HERE.parent / "deluge-base/stage.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def stage(deluge, dest, toolchain=None, commit="HEAD", plain_clang=False):
    base().stage(deluge, dest, toolchain, commit, WANTED)
    shutil.copytree(HERE / "overlay", dest, dirs_exist_ok=True)
    if plain_clang:
        text = Path(dest) / "src/base/site/text.cppm"
        before = 'consteval fmt<F> operator""_f()'
        assert before in text.read_text(), f"{text} has changed"
        text.write_text(text.read_text().replace(before, before.replace("consteval", "constexpr")))
    root = Path(dest) / "robin.toml"
    # `rules` is not in a table, so it comes first.
    rules = 'rules = ["cppspec.star"]\n\n'
    root.write_text(rules + root.read_text() + (HERE / "additions.toml").read_text())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge")
    parser.add_argument("dest")
    parser.add_argument("--toolchain")
    parser.add_argument("--commit", default="HEAD")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    options = parser.parse_args()
    stage(options.deluge, options.dest, options.toolchain, options.commit, options.plain_clang)
