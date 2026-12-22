# Spike: content-keyed BMIs (throwaway, 2026-12-22)

Question: if a BMI is keyed by source, headers, compiler, flags and the content of the BMIs it imports, does a second
checkout compile nothing, and does an edit rebuild only what it must?

Answer: yes, on Deluge's `src/base` (30 files in Thumb and ARM mode, 60 compiles, clang 24 dev, device libc++).

| Case | Result |
|---|---|
| Cold build | 60 compiles, 1.3 s at 8 jobs |
| Second checkout at another path, shared cache | 0 compiles, 0 scans, 49 ms, byte-identical |
| Touch every source | 0 compiles |
| Edit an implementation unit or leaf interface | 2 compiles (one per mode) |
| Edit `site/text.cppm`, or a comment in it | 32 compiles: every dependent |
| Edited tree against a clean build | byte-identical in all 6 edits |
| Two cold builds at once, one cache | right bytes, but 117 compiles for 60 units |
| 18 builds killed mid-compile, then resumed | every output right; one stray temp file left |

What makes it work: run the compiler from the checkout root with relative paths, plus
`-Xclang -fmodule-file-home-is-cwd -fdebug-compilation-dir=.`.

## Requirements this puts on the real engine
- Any edit to an interface changes its BMI, a trailing comment included (probe_bmi.sh; reduced BMIs too). Comparing BMI
  bytes therefore never stops a rebuild. Cause not investigated.
- Concurrent builds must share in-flight work, not only finished work.
- Temp files need an owner that clears them after a crash.

## Not covered
PCH, unity batches, linking, Cargo, generated sources, memory limits, sources edited during a build, and a new header that
shadows one found earlier. The patched `std` sources come from Deluge's own build tree.

Run: `cargo build --release && python3 run.py <deluge checkout> <scratch dir>`, then `python3 probe_kill.py <scratch dir>`
and `bash probe_bmi.sh <scratch dir>`. run.py empties its scratch dir first. probe_kill.py prints "all bytes right: False"
if a kill leaves a stray temp file, as it did here.

Repeated 2026-12-22 with the shipping clang 23.1.0 (`SPIKE_LLVM=<atfe>/bin python3 run.py ...`): every `run.py` check passed.
