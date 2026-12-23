"""Makes a folder that builds Deluge's base libraries with Robin. Only reads the Deluge checkout.

Usage: stage.py <deluge checkout> <new folder> [--toolchain <folder with atfe/ and llvm-runtimes/>] [--commit <name>]
"""

import argparse
import io
import os
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
WANTED = [
    "src/base",
    "src/board_config.h",
    "include",
    "scripts/std_module_source.py",
    "scripts/std_prelude.py",
]


def link(at, target):
    if sys.platform == "win32":
        import _winapi

        _winapi.CreateJunction(str(target), str(at))
    else:
        at.symlink_to(target)


def stage(deluge, dest, toolchain=None, commit="HEAD", more=()):
    """What `commit` of `deluge` has of WANTED and `more`, with the files that tell Robin how to build it."""
    deluge, dest = Path(deluge), Path(dest)
    dest.mkdir(parents=True)
    archive = subprocess.run(
        ["git", "-C", str(deluge), "archive", commit, "--", *WANTED, *more], capture_output=True, check=True
    ).stdout
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        files.extractall(dest, filter="data")
    shutil.copytree(HERE / "overlay", dest, dirs_exist_ok=True)
    shutil.copy(HERE / "robin_std.py", dest)
    shutil.rmtree(dest / "toolchain", ignore_errors=True)  # it has only the version's number
    link(dest / "toolchain", Path(os.path.realpath(toolchain or deluge / "toolchain/current")))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge")
    parser.add_argument("dest")
    parser.add_argument("--toolchain")
    parser.add_argument("--commit", default="HEAD")
    options = parser.parse_args()
    stage(options.deluge, options.dest, options.toolchain, options.commit)
