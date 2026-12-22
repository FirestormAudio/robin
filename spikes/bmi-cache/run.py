"""THROWAWAY. Drives the spike over Deluge's src/base. usage: run.py <deluge checkout> <scratch dir>"""
import hashlib, json, os, re, shutil, signal, subprocess, sys, time
from pathlib import Path
R, S = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
BIN = Path(__file__).parent.resolve() / "target/release/bmi-cache-spike"
LLVM = Path(os.environ.get('SPIKE_LLVM', Path.home() / 'GitHub/llvm-deluge-dev/install/bin'))
SR = (R / "toolchain/current/llvm-runtimes").resolve()
shutil.rmtree(S, ignore_errors=True); S.mkdir(parents=True)
bad = []
def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  [{detail}]" if detail else ""), flush=True)
    if not ok: bad.append(name)

def checkout(w):
    w.mkdir(parents=True)
    tar = subprocess.run(["git", "-C", R, "archive", "HEAD", "src/base", "include"], check=True, capture_output=True).stdout
    subprocess.run(["tar", "x", "-C", w], input=tar, check=True)
    (w / "gen").mkdir()
    for f in ["std.cppm", "std.compat.cppm", "std.body.h", "std.compat.body.h"]:
        if (R / "build/std_module" / f).exists(): shutil.copy(R / "build/std_module" / f, w / "gen")
    shutil.copytree(R / "build/std_overlay", w / "gen/overlay")
A, B = S / "a", S / "a/much/longer/path/elsewhere/b"
B = S / "much/longer/path/elsewhere/b"
checkout(A); checkout(B)
srcs = ["gen/std.cppm", "gen/std.compat.cppm"] + sorted(str(p.relative_to(A)) for p in (A / "src/base").rglob("*.cppm"))
srcs += ["src/base/log/no_sink.cpp", "src/base/text/number_format.cpp", "src/base/contract/violation_device.cpp"]
flags = f"""--target=armv7a-none-eabihf -mcpu=cortex-a9 -mfpu=neon-fp16 -mfloat-abi=hard -mno-unaligned-access --sysroot={SR}
 -stdlib=libc++ -std=gnu++26 -fsigned-char -D_GNU_SOURCE -g -Og -fno-rtti -funwind-tables -Wno-reserved-module-identifier -fconstexpr-steps=100000000
 -Xclang -fmodule-file-home-is-cwd -fdebug-compilation-dir=. -isystem gen/overlay -isystem {SR}/share/libc++/v1
 -Iinclude -Isrc/base/events/include -Isrc/base/contract/include -Isrc -Isrc/base
 -DDELUGE_LOG_FLOOR=1 -DDELUGE_CONTRACT_HOST=0 -DDELUGE_CONTRACT_AUDIT=1 -DDELUGE_SITE_DEVICE_RECORDS=1""".split()
spec = S / "spike.json"
spec.write_text(json.dumps(dict(compiler=str(LLVM/"clang++"), scanner=str(LLVM/"clang-scan-deps"), flags=flags,
    configs={"thumb": ["-mthumb"], "arm": ["-marm"]}, sources=srcs)))
def cmd(w, cache): return [str(BIN), str(spec), str(w), str(cache), "8"]
def build(w, cache):
    p = subprocess.run(cmd(w, cache), capture_output=True, text=True)
    if p.returncode: print(p.stderr[-3500:]); sys.exit(1)
    return json.loads(p.stdout)
def tree(w):
    return {str(p.relative_to(w/"out")): hashlib.sha256(p.read_bytes()).hexdigest() for c in ("thumb","arm") for p in (w/"out"/c).rglob("*") if p.is_file()}
def brief(r): return f"{r['compiles']} compiles, {r['scans']} scans, {r['ms']} ms"

# Independent of the engine: the import graph by regex, and textual includes.
def graph(w):
    prov, imps, mod = {}, {}, {}
    for s in srcs:
        t = re.sub(r"//.*|/\*.*?\*/", "", (w/s).read_text())
        m = re.search(r"^(export )?module ([\w.]+)(:\w+)?;", t, re.M)
        base = m and m[2]
        if m and m[1]: prov[m[2] + (m[3] or "")] = s
        imps[s] = [base + i if i.startswith(":") else i for i in re.findall(r"^(?:export )?import ([\w.:]+);", t, re.M)]
        if m and not m[1] : imps[s].append(base)
    return {s: {prov[i] for i in v} for s, v in imps.items()}
def users(w, seeds):
    g, out = graph(w), set(seeds)
    while more := {s for s, d in g.items() if d & out} - out: out |= more
    return out
def both(ss): return {f"{c}:{s}" for c in ("thumb","arm") for s in ss}

C = S / "cache"
r = build(A, C); n = r["units"]
check("cold build in A compiles every unit", r["compiles"] == n, f"{n} units; {brief(r)}")
base = tree(A)
r = build(B, C)
check("second checkout compiles nothing", r["compiles"] == 0 and r["scans"] == 0, brief(r))
check("second checkout's outputs are byte-identical", tree(B) == base, f"{len(base)} files")
fresh = build(B, S / "cache-b0")
shutil.rmtree(B/"out"); fresh = build(B, S / "cache-b")
check("B built alone from an empty cache gives the same bytes", tree(B) == base, brief(fresh))
check("thumb and arm BMIs differ", base["thumb/bmi/std.pcm"] != base["arm/bmi/std.pcm"])
r = build(A, C); check("no-op", r["compiles"] == r["scans"] == 0, brief(r))
for s in srcs: os.utime(A/s)
r = build(A, C); check("touching every source compiles nothing", r["compiles"] == r["scans"] == 0, brief(r))

clean_n = 0
def edit(name, rel, change, seeds=None, exact=True):
    global clean_n
    p = A/rel; old = p.read_text(); new = change(old); assert new != old, name
    p.write_text(new)
    want = both(users(A, seeds or {rel}))
    r = build(A, C); got = set(r["compiled"])
    ok = got == want if exact else got <= want and both(seeds or {rel}) <= got
    check(f"{name}: rebuilds {'exactly' if exact else 'at most'} its users", ok, f"{len(got)} of {len(want)} possible, {n} total; {r['ms']} ms")
    if not ok: print("   extra", sorted(got-want)[:5], "missing", sorted(want-got)[:5])
    # correctness: same bytes as a clean build of the edited tree elsewhere with an empty cache
    clean_n += 1; w = S / f"clean{clean_n}"; shutil.copytree(A, w, ignore=shutil.ignore_patterns("out"))
    build(w, S / f"cache-clean{clean_n}")
    check(f"{name}: same bytes as a clean build", tree(w) == tree(A)); shutil.rmtree(w)
    r2 = build(B, C); check(f"{name}: other checkout unaffected", r2["compiles"] == 0 and tree(B) == base)
    p.write_text(old); r = build(A, C)
    check(f"{name}: reverting compiles nothing", r["compiles"] == 0 and tree(A) == base, brief(r))
    return got
code = "\nnamespace robin_spike { int added(int x) { return x + 1; } }\n"
edit("implementation unit", "src/base/text/number_format.cpp", lambda t: t + code)
edit("leaf interface", "src/base/numeric/fixed_point.cppm", lambda t: t + "\nexport namespace robin_spike { int added(int x) { return x + 1; } }\n")
edit("deep interface", "src/base/site/text.cppm", lambda t: t + "\nexport namespace robin_spike { int added(int x) { return x + 1; } }\n", exact=False)
edit("trailing comment in a deep interface", "src/base/site/text.cppm", lambda t: t + "// a comment\n", exact=False)
edit("comment above code in a deep interface", "src/base/site/text.cppm", lambda t: "// a comment\n" + t, exact=False)
hdr = "deluge_base_events.h"; hp = next(str(p.relative_to(A)) for p in (A/"src/base").rglob(hdr))
inc = {s for s in srcs if re.search(r'#\s*include "(deluge_base_events|deluge_base_contract|libdeluge/trace)\.h"', (A/s).read_text())}
edit("textual header", hp, lambda t: t.rstrip() + "\n// a comment\n", seeds={s for s in inc if hdr in (A/s).read_text()}, exact=False)

# two checkouts, one empty cache, at once
for w in (A, B): shutil.rmtree(w/"out")
C2 = S/"cache2"; ps = [subprocess.Popen(cmd(w, C2), stdout=subprocess.PIPE, text=True) for w in (A, B)]
rs = [json.loads(p.communicate()[0]) for p in ps]
check("two concurrent cold builds sharing a cache", tree(A) == tree(B) == base, f"{rs[0]['compiles']}+{rs[1]['compiles']} compiles for {n} units")

ok = True; resumed = []
for delay in (0.3, 0.8, 1.2, 1.6, 2.0, 2.5):
    c = S/f"kill{delay}"; shutil.rmtree(A/"out")
    p = subprocess.Popen(cmd(A, c), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    time.sleep(delay); done = p.poll() is not None
    if not done: os.killpg(p.pid, signal.SIGKILL)
    p.wait(); r = build(A, c); ok &= tree(A) == base; resumed.append(f"{delay}s{'(finished)' if done else ''}→{r['compiles']} left")
check("killed builds resume to the right bytes", ok, ", ".join(resumed))
print("\nFAILED: " + ", ".join(bad) if bad else "\nall passed")
