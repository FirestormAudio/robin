"""Makes a folder that builds Deluge with Robin. Only reads the Deluge checkout.

Usage: stage.py <deluge checkout> <new folder> [--toolchain <folder with atfe/ and llvm-runtimes/>] [--commit <name>]
                [--plain-clang]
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
VERSIONS = dict(line.split("=", 1) for line in (HERE / "versions.env").read_text().splitlines() if "=" in line)
COMMIT = VERSIONS["DELUGE_COMMIT"]


def link(at, target):
    if sys.platform == "win32":
        import _winapi

        _winapi.CreateJunction(str(target), str(at))
    else:
        at.symlink_to(target)


def patch(dest, name):
    """Changes Deluge's own files. Fails if they are not those that the patch was made for."""
    # `dest` may be in a repository, and Git would then take the paths for that one's.
    environment = {**os.environ, "GIT_CEILING_DIRECTORIES": str(dest.parent)}
    command = ["git", "apply", str(HERE / "patches" / f"{name}.patch")]
    subprocess.run(command, cwd=dest, env=environment, check=True)


def stage(deluge, dest, toolchain=None, commit=COMMIT, plain_clang=False):
    """The files of `commit` of `deluge`, with those that tell Robin how to build them."""
    deluge, dest = Path(deluge), Path(dest).resolve()
    dest.mkdir(parents=True)
    # Only tests that Windows cannot run need those, and they have symbolic links.
    paths = [".", ":(exclude)tests/golden"] if sys.platform == "win32" else ["."]
    # Without the line endings that Git has on Windows.
    archive = subprocess.run(
        ["git", "-C", str(deluge), "-c", "core.autocrlf=false", "archive", commit, "--", *paths],
        capture_output=True,
        check=True,
    ).stdout
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        files.extractall(dest, filter="data")
    # On a disk that takes capitals for small letters, <version> would find it.
    (dest / "third_party/clap/VERSION").unlink()
    shutil.copytree(HERE / "overlay", dest, dirs_exist_ok=True)
    shutil.rmtree(dest / "toolchain", ignore_errors=True)  # it has only the version's number
    link(dest / "toolchain", Path(os.path.realpath(toolchain or deluge / "toolchain/current")))
    patch(dest, "link-list")
    if sys.platform == "darwin":
        patch(dest, "mac")
    if plain_clang:
        patch(dest, "plain-clang")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge")
    parser.add_argument("dest")
    parser.add_argument("--toolchain")
    parser.add_argument("--commit", default=COMMIT)
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    options = parser.parse_args()
    stage(options.deluge, options.dest, options.toolchain, options.commit, options.plain_clang)
