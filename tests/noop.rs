//! How long a build with nothing to do takes. Run it by name, with an optimised Robin:
//! `cargo test --release --test noop -- --ignored --nocapture`
mod common;
use common::Space;

#[test]
#[ignore]
fn noop_on_3000_units_is_under_a_second() {
    const LIBRARIES: usize = 30;
    const MODULES: usize = 50;
    let s = Space::empty();
    s.put(
        "robin.toml",
        &format!(
            "[toolchain.host]\n{}\n\n[platform.host]\ntoolchain = \"host\"\nflags = [\"-std=c++23\"]\n\n[profile.dev]\n\n[build.debug]\nplatform = \"host\"\nprofile = \"dev\"\n",
            common::toolchain()
        ),
    );
    for h in 0..40 {
        s.put(&format!("include/h{h}.h"), &format!("#pragma once\n#define H{h} {h}\n"));
    }
    let headers: String = (0..40).map(|h| format!("#include \"h{h}.h\"\n")).collect();
    for l in 0..LIBRARIES {
        let deps = if l == 0 { String::new() } else { format!("deps = [\"l{}\"]\n", l - 1) };
        s.put(
            &format!("l{l}/robin.toml"),
            &format!(
                "[library.l{l}]\nsources = [\"*.cpp\", \"*.cppm\"]\n{deps}public.include_dirs = [\"../include\"]\n"
            ),
        );
        for m in 0..MODULES {
            let imports = if l == 0 { String::new() } else { format!("import m{}_{m};\n", l - 1) };
            s.put(
                &format!("l{l}/m{m}.cppm"),
                &format!("module;\n{headers}export module m{l}_{m};\n{imports}export int f{l}_{m}();\n"),
            );
            s.put(&format!("l{l}/m{m}.cpp"), &format!("module m{l}_{m};\nint f{l}_{m}() {{ return {m}; }}\n"));
        }
    }
    let cold = s.build(&["debug"]);
    assert_eq!(cold.units, 2 * LIBRARIES * MODULES);
    // Timestamps are only trusted once they are two seconds old.
    std::thread::sleep(std::time::Duration::from_secs(2));
    s.build(&["debug"]);
    let mut times = Vec::new();
    for _ in 0..5 {
        let begun = std::time::Instant::now();
        let again = s.build(&["debug"]);
        times.push(begun.elapsed().as_millis());
        assert_eq!((again.list(), again.scans), (vec![], 0));
    }
    times.sort();
    println!("cold {} ms, nothing to do {times:?} ms", cold.ms);
    assert!(times[2] < 1000, "{times:?}");
}
