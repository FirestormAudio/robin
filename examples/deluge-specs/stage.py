"""Makes a folder that builds and tests Deluge's specs with Robin. Only reads the Deluge checkout.

Usage: stage.py <deluge checkout> <new folder> [--toolchain <folder with atfe/ and llvm-runtimes/>] [--commit <name>]
"""

import argparse
import importlib.util
import shutil
from pathlib import Path

HERE = Path(__file__).resolve().parent
WANTED = [
    "src/dsp",
    "src/platform/host/compat",
    "third_party/gsl",
]


def base():
    """The stage.py of the base libraries, which this adds to."""
    spec = importlib.util.spec_from_file_location("base_stage", HERE.parent / "deluge-base/stage.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def stage(deluge, dest, toolchain=None, commit="HEAD"):
    base().stage(deluge, dest, toolchain, commit, WANTED)
    shutil.copytree(HERE / "overlay", dest, dirs_exist_ok=True)
    with (Path(dest) / "robin.toml").open("a") as root:
        root.write((HERE / "additions.toml").read_text())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge")
    parser.add_argument("dest")
    parser.add_argument("--toolchain")
    parser.add_argument("--commit", default="HEAD")
    options = parser.parse_args()
    stage(options.deluge, options.dest, options.toolchain, options.commit)
