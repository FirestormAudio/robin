"""Builds Deluge's app for a computer with Robin, links the simulator golden_vt_render and runs Deluge's own gates.

Usage: check_app.py <deluge checkout> <scratch folder> [--build <name>] [--robin <program>] [--toolchain <folder>]
                    [--commit <name>] [--plain-clang] [--cmake <build folder> | --no-cmake] [--jobs <number>]
                    [--cache <folder>] [<gate> ...]

Without the names of gates, it runs those that Deluge runs for every pull request, or all if there are none of those.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import check
from check import HERE, need
from stage import stage

# For each build, the simulator that Deluge's scripts make with CMake's of the same name, where that is, and the
# README's tables of its flags. The last is only built: running it takes a Rust standard library with ThreadSanitizer.
SIMDE = ["For the app", "For the app with SIMDe"]
BUILDS = {
    "host-app": ("golden-vt-render", "build/host-app", SIMDE),
    "host-app-arm": ("golden-vt-render-arm", "build/host-app-arm", ["For the app"]),
    "host-app-asan": ("golden-vt-render-asan", "build/host-app-asan", SIMDE),
    "host-app-cov": ("golden-vt-render-cov", "build/coverage/host-app", SIMDE),
    "host-app-tsan": (None, "build-embassy-hostapp-tsan", SIMDE),
}

# Gates that fail with CMake's build too. The README says why.
FAIL = {"app-asan-preset-load", "app-asan-ui-scenes-spec"}


def place_objects(root, build):
    """Some specs read the app's objects, to see what they refer to. Puts them where CMake would, by their sources."""
    folder = root / ".robin/out/objects"
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    listed = json.loads((root / ".robin/out" / build / "host_app.link.json").read_text())
    [archive] = [root / a["path"] for a in listed["archives"] if a["target"] == "deluge_app"]
    subprocess.run(["ar", "x", str(archive)], cwd=folder, check=True)
    for path in list(folder.iterdir()):
        name = path.name.replace("__", "/").removeprefix("src/deluge/")
        (folder / name).parent.mkdir(parents=True, exist_ok=True)
        path.rename(folder / name)


def link(root, build, product):
    """Builds golden_vt_render with Cargo, as Deluge's scripts do but with Robin's libraries. Returns where it is."""
    sys.path.insert(0, str(root / "scripts/tasks"))
    import test_builds

    simulator = test_builds.products(root)[product]
    environment = {
        **os.environ,
        "CARGO_TARGET_DIR": str(root / test_builds.SHARED_TARGET_SUBDIR),
        "DELUGE_HOSTAPP_LINK_LIST": str(root / ".robin/out" / build / "host_app.link.json"),
    }
    for step in simulator.steps(root):
        done = subprocess.run(
            step.argv, cwd=step.cwd, env=environment | step.env, capture_output=True, text=True, errors="replace"
        )
        need(done.returncode == 0, f"{' '.join(step.argv)}:\n{done.stderr[-8000:]}")
    return simulator.outputs(root)[0]


def run_gates(root, product, names, jobs):
    """Runs Deluge's gates `names` of the simulator `product`, with Deluge's own runner."""
    import harness_registry

    registry = harness_registry.load_registry(root)
    gates = [gate for gate in registry if gate.builds == [product] and gate.runner == "scenario"]
    always = [gate.name for gate in gates if gate.status == "gate" and set(gate.requires) <= {"clang-asan"}]
    names = names or [gate.name for gate in gates if gate.name in always and gate.tier == "pr"] or always
    unknown = set(names) - {gate.name for gate in gates}
    need(names and not unknown, f"{product} has no gate {sorted(unknown)}")
    command = [sys.executable, "scripts/tasks/task-test.py", "--prebuilt", "--jobs", str(jobs), *names]
    # Where this is set, the runner looks for the simulator there.
    environment = {name: value for name, value in os.environ.items() if name != "CARGO_TARGET_DIR"}
    done = subprocess.run(command, cwd=root, env=environment, capture_output=True, text=True, errors="replace")
    (root.parent / "gates.log").write_text(done.stdout + done.stderr)
    passed = set(re.findall(r"^([\w-]+): PASS$", done.stdout, re.MULTILINE))
    failed = set(names) - passed
    need(done.returncode == 0 or failed, f"Deluge's runner failed; see {root.parent / 'gates.log'}")
    need(failed <= FAIL, f"these gates failed: {sorted(failed - FAIL)}; see {root.parent / 'gates.log'}")
    print(f"{len(passed)} gates pass" + (f", known to fail: {sorted(failed)}" if failed else ""))


def measure(root, program):
    """Runs one scenario with the simulator that measures coverage, and sees whether it did."""
    profile = root / "build/coverage/one.profraw"
    environment = {**os.environ, "GOLDEN_SCENARIO": "scenes_spec", "SCENES_SPEC": "clip_commands_spec"}
    # The app writes down what runs while it does, for which its compiler flags want the `%c`.
    environment["LLVM_PROFILE_FILE"] = str(profile.with_name("one%c.profraw"))
    done = subprocess.run([program], cwd=root, env=environment, capture_output=True, text=True, errors="replace")
    need(done.returncode == 0, f"the scenario failed:\n{done.stdout[-4000:]}{done.stderr[-4000:]}")
    tools = root / ".robin/tc/host/root/bin"
    data = profile.with_name("one.profdata")
    subprocess.run([tools / "llvm-profdata", "merge", "-o", data, profile], check=True)
    report = [tools / "llvm-cov", "export", "-summary-only", "-instr-profile", data, program]
    said = subprocess.run(report, cwd=root, capture_output=True, check=True, text=True).stdout
    files = json.loads(said)["data"][0]["files"]
    reached = [file for file in files if "src/deluge/" in file["filename"] and file["summary"]["lines"]["covered"]]
    need(len(reached) > 100, f"it reached only {len(reached)} of the app's files")
    print(f"it measures: one scenario reached {len(reached)} of the app's files")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("deluge", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("gates", nargs="*")
    parser.add_argument("--build", choices=BUILDS, default="host-app")
    parser.add_argument("--robin", type=Path, default=HERE.parents[1] / "target/release/robin")
    parser.add_argument("--toolchain", type=Path)
    parser.add_argument("--commit", default="HEAD", help="the Deluge commit to build")
    parser.add_argument("--plain-clang", action="store_true", help="for a Clang with the bug that the README describes")
    parser.add_argument("--cmake", type=Path, help="CMake's build of the same commit, which need only be configured")
    parser.add_argument("--no-cmake", action="store_true", help="do not compare the flags")
    parser.add_argument("--cache", type=Path, help=check.CACHE_HELP)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() // 2 or 1, help="gates to run at once")
    options = parser.parse_args()
    build = options.build
    product, cmake_folder, headings = BUILDS[build]
    scratch = options.scratch.resolve() / f"robin-deluge-{build}"
    shutil.rmtree(scratch, ignore_errors=True)
    root = scratch / "checkout"
    stage(options.deluge.resolve(), root, options.toolchain, options.commit, options.plain_clang)
    # Deluge's scripts take the repository they are in for the checkout.
    subprocess.run(["git", "init", "-q"], cwd=root, check=True)

    environment = {**os.environ, "ROBIN_CACHE": str((options.cache or scratch / "cache").resolve())}

    def robin(*args):
        command = [str(options.robin.resolve()), *args, "-C", str(root)]
        return subprocess.run(command, env=environment, capture_output=True, text=True, errors="replace")

    done = robin("build", f"{build}:host_app", "-v")
    need(done.returncode == 0, f"robin build:\n{(done.stdout + done.stderr)[-8000:]}")
    print(f"{build} builds")
    if not options.no_cmake:
        cmake = (options.cmake or options.deluge / cmake_folder).resolve()
        home = re.search(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.*)$", (cmake / "CMakeCache.txt").read_text(), re.MULTILINE)
        tree = Path(home[1]).parents[2]
        if options.cache:
            ours = check.queried_commands(root, build, ["host_app"], robin)
        else:
            ours = check.robin_commands(root, done.stdout + done.stderr)
        check.compare_flags(ours, check.cmake_commands(tree, cmake), headings, queried=bool(options.cache))
        check.compare_generated(root, tree, cmake)
    if product:
        place_objects(root, build)
        program = link(root, build, product)
        print("golden_vt_render links")
        if build == "host-app-cov":
            measure(root, program)
        else:
            run_gates(root, product, options.gates, options.jobs)
    print("all checks passed")


if __name__ == "__main__":
    main()
