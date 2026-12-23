"""Builds Deluge's specs with Clang's sanitizers and runs them.

Usage: check_sanitized.py <deluge checkout> <scratch folder> [--robin <program>] [--toolchain <folder>]
                          [--commit <name>] [--plain-clang] [--cache <folder>] [<build> ...]
"""

import argparse
import os
import shutil
import subprocess
from pathlib import Path
from xml.etree import ElementTree

from check import FAIL_WITH_PLAIN_CLANG, HERE, need
from stage import stage

# For each build, the tests for which a sanitizer finds something in Deluge's code. The README says what.
COMMON = {
    "clean_codec_spec",
    "clean_gate_spec",
    "clip_schema_spec",
    "document_params_spec",
    "document_spec",
    "dsp_diff_O0",
    "dsp_diff_O2",
    "output_schema_spec",
    "param_schema_spec",
}
MEMORY = {
    "base_profile_spec",
    "bench_runner_spec",
    "delay_arena_spec",
    "notices_spec",
    "retire_list_spec",
    "shell_host_ui_buttons_spec",
    "slicer_preview_spec",
    "song_preview_decode_spec",
}
BUILDS = {"specs-ubsan": (863, COMMON), "specs-asan": (863, COMMON | MEMORY), "stress": (8, set())}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("builds", nargs="*", help=f"of {', '.join(BUILDS)} (default: all)")
    parser.add_argument("--robin", type=Path, default=HERE.parents[1] / "target/release/robin")
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default="HEAD", help="the Deluge commit to build")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    parser.add_argument("--cache", type=Path, help="keep Robin's cache in this folder")
    options = parser.parse_args()
    builds = options.builds or list(BUILDS)
    need(set(builds) <= set(BUILDS), f"the builds are {', '.join(BUILDS)}")
    scratch = options.scratch.resolve() / "robin-deluge-sanitized"
    shutil.rmtree(scratch, ignore_errors=True)
    root = scratch / "checkout"
    stage(options.deluge.resolve(), root, options.toolchain, options.commit, options.plain_clang)
    environment = {
        **os.environ,
        "ROBIN_CACHE": str((options.cache or scratch / "cache").resolve()),
        # GCC's std::stable_sort gives back its memory in another way than it got it.
        "ASAN_OPTIONS": "alloc_dealloc_mismatch=0",
    }

    def robin(*args):
        command = [str(options.robin.resolve()), *args, "-C", str(root)]
        output = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT}
        return subprocess.run(command, env=environment, text=True, errors="replace", **output)

    for build in builds:
        results = scratch / f"{build}.xml"
        done = robin("test", build, "--junit", str(results))
        need(results.exists(), f"robin test {build}:\n{done.stdout[-8000:]}")
        cases = list(ElementTree.parse(results).getroot().iter("testcase"))
        failed = {case.get("name") for case in cases if case.find("failure") is not None}
        count, known = BUILDS[build]
        wrong = (failed ^ known) - (FAIL_WITH_PLAIN_CLANG if options.plain_clang else set())
        need(len(cases) == count, f"{build}: {len(cases)} tests ran, not {count}")
        need(not wrong, f"{build}: other tests fail than expected: {sorted(wrong)}\n{done.stdout[-8000:]}")
        print(f"{build}: {len(cases) - len(failed)} tests pass" + (f", {len(failed)} known to fail" if failed else ""))
    if "specs-asan" in builds:
        # Nothing runs it: it goes on until it finds something.
        done = robin("build", "specs-asan:memmove_fuzz")
        need(done.returncode == 0, f"robin build:\n{done.stdout[-8000:]}")
        print("the fuzzer builds")
    print("all checks passed")


if __name__ == "__main__":
    main()
