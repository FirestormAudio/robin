"""Makes a folder that builds and runs Deluge's host tests with Robin. Only reads the Deluge checkout.

Usage: stage.py <deluge checkout> <new folder> [--toolchain <folder with atfe/ and llvm-runtimes/>] [--commit <name>]
                [--plain-clang]
"""

import argparse
import importlib.util
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

def base():
    """The stage.py of the base libraries, which this adds to."""
    spec = importlib.util.spec_from_file_location("base_stage", HERE.parent / "deluge-base/stage.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def stage(deluge, dest, toolchain=None, commit="HEAD", plain_clang=False):
    base().stage(deluge, dest, toolchain, commit, ["."])
    # On a disk that takes capitals for small letters, <version> would find it.
    (Path(dest) / "third_party/clap/VERSION").unlink()
    shutil.copytree(HERE / "overlay", dest, dirs_exist_ok=True)
    if sys.platform == "darwin":
        spec = Path(dest) / "tests/unit/harness/snapshot_tools_spec.cpp"
        before = "#include <stdlib.h>\n"
        assert before in spec.read_text(), f"{spec} has changed"
        spec.write_text(spec.read_text().replace(before, before + "#include <unistd.h>\n"))
    if plain_clang:
        text = Path(dest) / "src/base/site/text.cppm"
        before = 'consteval fmt<F> operator""_f()'
        assert before in text.read_text(), f"{text} has changed"
        text.write_text(text.read_text().replace(before, before.replace("consteval", "constexpr")))
    root = Path(dest) / "robin.toml"
    # `rules` is not in a table, so it comes first.
    rules = 'rules = ["cppspec.star", "l10n.star"]\n\n'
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
