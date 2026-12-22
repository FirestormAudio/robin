"""THROWAWAY: SIGKILL builds mid-compile, in parallel checkouts, and compare the resumed result. usage: probe_kill.py <run.py's scratch>"""
import hashlib, json, os, shutil, signal, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
S = Path(sys.argv[1]); BIN = Path(__file__).parent.resolve()/"target/release/bmi-cache-spike"; K = S/"kills"
shutil.rmtree(K, ignore_errors=True); K.mkdir()
tree = lambda w: {str(p.relative_to(w)): hashlib.sha256(p.read_bytes()).hexdigest() for c in ("thumb","arm") for p in (w/"out"/c).rglob("*") if p.is_file()}
base = tree(S/"much/longer/path/elsewhere/b")
def one(i):
    w, c = K/f"w{i}", K/f"c{i}"; shutil.copytree(S/"a", w, ignore=shutil.ignore_patterns("out"))
    cmd = [str(BIN), str(S/"spike.json"), str(w), str(c), "4"]
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    want = 1 + i * 3   # kill once this many actions are published, so it lands mid-compile
    while p.poll() is None and (not (c/"action").exists() or len(list((c/"action").iterdir())) < want): time.sleep(.002)
    killed = p.poll() is None
    if killed: os.killpg(p.pid, signal.SIGKILL)
    p.wait(); left = json.loads(subprocess.run(cmd, capture_output=True, text=True, check=True).stdout)["compiles"]
    return killed, left, tree(w) == base
with ThreadPoolExecutor(4) as ex: rs = list(ex.map(one, range(18)))
print("killed mid-compile:", sum(k and 0 < l < 60 for k, l, _ in rs), "of", len(rs), "| left to do:", [l for _, l, _ in rs], "| all bytes right:", all(o for *_, o in rs))
