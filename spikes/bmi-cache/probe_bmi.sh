# THROWAWAY: which edits leave a BMI's bytes alone? usage: probe_bmi.sh <scratch>
W=$(mktemp -d "$1/bmi.XXXX"); cd $W; CXX=~/GitHub/llvm-deluge-dev/install/bin/clang++
base='export module m;
export int f(int x);
int f(int x) { return x + 1; }
export inline int g(int x) { return x; }'
one() { printf '%s\n' "$2" > m.cppm; $CXX -std=gnu++26 $3 -Xclang -fmodule-file-home-is-cwd -c m.cppm -fmodule-output=$1.pcm -o $1.o 2>&1 | head -5; sha256sum < $1.pcm | cut -c1-12; }
for f in "-Og -g" "-Og" "-Og -fmodules-reduced-bmi" "-Og -fno-modules-reduced-bmi"; do
 echo "[$f] base $(one a "$base" "$f") | same-length body edit $(one b "${base/x + 1/x + 2}" "$f") | longer body $(one c "${base/x + 1/x + 100}" "$f") | trailing comment $(one d "$base
// hi" "$f") | inline body $(one e "${base/return x; /return 7; }" "$f")"
done
$CXX -cc1 -help | grep -iE 'reduced-bmi|modules-(hash|skip|embed)|validate.*content' 
