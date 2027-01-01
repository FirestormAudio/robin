//! Products: what commands make from programs and link lists.
mod common;
use common::{Space, stderr};

/// The fixture with a program `prog` and the product `pack`, whose table `text` is.
fn with(text: &str) -> Space {
    let s = Space::small();
    s.put("robin.toml", &format!("{}\n[tool.sh]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\n");
    s.put("prog/main.cpp", "int main() { return 0; }\n");
    s.put("pack/robin.toml", text);
    s
}

fn refused(text: &str, args: &[&str], what: &str) {
    let s = with(text);
    let out = s.try_build(args);
    assert_eq!(out.status.code(), Some(2), "{text}\n{}", stderr(&out));
    assert!(stderr(&out).contains(what), "{text}\n{}", stderr(&out));
}

/// The table of `pack` with these `outputs`.
fn pack(outputs: &str) -> String {
    format!("[product.pack]\nrun = [\"{{sh}}\", \"pack.sh\", \"{{prog}}\", \"{{out}}\"]\noutputs = {outputs}\n")
}

#[test]
fn mistakes_in_a_product_are_named() {
    let fine = pack("[\"a.bin\"]");
    for (text, what) in [
        (pack("[]"), "pack/robin.toml: product `pack`: it needs `outputs`"),
        (pack("[\"../x\"]"), "pack/robin.toml: product `pack`: `../x` leaves the folder of outputs"),
        (pack("[\"a.bin\", \"./a.bin\"]"), "product `pack`: `a.bin` is twice in `outputs`"),
        (
            pack("[\"a\", \"a/b\"]"),
            "`a/b`, an output of product `pack`, is inside `a`, which is an output of product `pack`",
        ),
        (pack("[\"prog\"]"), "product `pack`: `prog` is the output of executable `prog`"),
        (
            pack("[\"prog/a\"]"),
            "`prog/a`, an output of product `pack`, is inside `prog`, which is the output of executable `prog`",
        ),
        (fine.replace("{prog}", "{nothing}"), "product `pack`: there is nothing called `nothing`"),
        (format!("{fine}env.A = \"{{nothing}}\"\n"), "product `pack`: there is nothing called `nothing`"),
        (fine.replace("{prog}", "{text}"), "product `pack`: products cannot have `{text}`"),
        (fine.replace("{prog}", "{cxx}"), "product `pack`: products cannot have `{cxx}`"),
        (format!("{fine}only = [\"nowhere\"]\n"), "product `pack`: only: `nowhere` is not a platform"),
        ("[product.pack]\nrun = []\noutputs = [\"a\"]\n".into(), "product `pack`: it needs a program in `run`"),
        (format!("{fine}[library.pack]\nsources = []\n"), "target `pack` is declared in both"),
        (
            format!("{fine}{}", fine.replace("product.pack", "product.two")),
            "products `pack` and `two` both write `a.bin`",
        ),
        (format!("{fine}[test.t]\nrun = \"prog\"\noutput = \"a.bin\"\n"), "`a.bin` is an output of test `t`"),
    ] {
        refused(&text, &["debug"], what);
    }
}

#[test]
fn a_query_says_that_it_is_about_targets() {
    let s = with(&pack("[\"a.bin\"]"));
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    let out = command.args(["query", "debug", "pack", "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache).output();
    let out = out.unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("`pack` is a product, which only `robin build` takes"), "{}", stderr(&out));
}

#[test]
fn jobs_is_robins_own_name() {
    let s = with(&pack("[\"a.bin\"]"));
    s.put("robin.toml", &format!("{}\n[option.jobs]\ndefault = \"1\"\n", s.read("robin.toml")));
    let out = s.try_build(&["debug"]);
    assert!(stderr(&out).contains("`jobs` cannot be the name of an option"), "{}", stderr(&out));
}

#[test]
fn a_build_has_a_product_if_it_has_what_that_needs() {
    let only = format!("{}only = [\"debug\"]\n", pack("[\"a.bin\"]"));
    refused(&only, &["release:pack"], "`pack` is not in the build `release`, only in debug");
    let s = with(&pack("[\"a.bin\"]"));
    s.edit("prog/robin.toml", "sources", "only = [\"debug\"]\nsources");
    let out = s.try_build(&["release:pack"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("`prog` is not in the build `release`, only in debug"), "{}", stderr(&out));
    refused(&pack("[\"a.bin\"]"), &["debug:pick"], "there is no target `pick`");
}

#[cfg(unix)]
mod made {
    use super::{Space, stderr, with};
    use crate::common::Report;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const PACK: &str = "[product.pack]\nrun = [\"{sh}\", \"pack.sh\", \"{prog}\", \"{out}\", \"{jobs}\"]\n\
                        outputs = [\"pack.txt\", \"sub/size.txt\"]\n";
    const SCRIPT: &str = "echo $1 > $2/pack.txt\necho $3 >> $2/pack.txt\nmkdir $2/sub\necho 1 > $2/sub/size.txt\n";

    fn space(script: &str) -> Space {
        let s = with(PACK);
        s.put("pack.sh", script);
        s
    }

    /// Which of the two outputs there are.
    fn there(s: &Space) -> [bool; 2] {
        ["pack.txt", "sub/size.txt"].map(|file| s.root.join(".robin/out/debug").join(file).exists())
    }

    fn fails(s: &Space, args: &[&str]) -> String {
        let out = s.try_build(args);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        stderr(&out)
    }

    fn products(report: &Report) -> Vec<String> {
        report.list().into_iter().filter(|ran| ran.starts_with("product ")).collect()
    }

    #[test]
    fn makes_its_outputs() {
        let s = space(SCRIPT);
        s.build(&["debug:pack"]);
        assert_eq!(there(&s), [true, true]);
        let text = s.read(".robin/out/debug/pack.txt");
        let (program, jobs) = text.trim().split_once('\n').unwrap();
        assert!(Path::new(program).is_absolute() && Path::new(program).is_file(), "{text}");
        assert!(jobs.parse::<usize>().unwrap() >= 1, "{text}");
        // Nothing unfinished stays behind.
        assert_eq!(crate::common::files(&s.root.join(".robin/tmp")), [""; 0].map(std::path::PathBuf::from));
    }

    #[test]
    fn may_use_no_more_cores_than_robin() {
        let s = space(SCRIPT);
        s.build(&["debug:pack", "-j", "1"]);
        assert!(s.read(".robin/out/debug/pack.txt").ends_with("\n1\n"));
    }

    #[test]
    fn comes_with_the_whole_build() {
        let s = space(SCRIPT);
        assert!(products(&s.build(&["debug:prog"])).is_empty());
        assert_eq!(there(&s), [false, false]);
        assert_eq!(products(&s.build(&["debug"])), ["product pack"]);
        assert_eq!(there(&s), [true, true]);
    }

    #[test]
    fn runs_every_time() {
        let s = space(SCRIPT);
        s.build(&["debug:pack"]);
        s.put("pack.sh", &SCRIPT.replace("echo 1", "echo 2"));
        assert_eq!(s.build(&["debug:pack"]).list(), ["product pack"]);
        assert_eq!(s.read(".robin/out/debug/sub/size.txt"), "2\n");
    }

    #[test]
    fn a_failed_build_leaves_no_old_one() {
        for args in [&["debug:pack"][..], &["debug:pack", "-k"]] {
            let s = space(SCRIPT);
            s.build(&["debug:pack"]);
            assert_eq!(there(&s), [true, true]);
            s.put("prog/main.cpp", "int main() { return nothing; }\n");
            let said = fails(&s, args);
            assert!(said.contains("nothing") && !said.contains("product pack"), "{said}");
            assert_eq!(there(&s), [false, false]);
        }
    }

    #[test]
    fn keep_going_makes_what_it_can() {
        let s = space(SCRIPT);
        s.put("bad/robin.toml", "[library.bad]\nsources = [\"bad.cpp\"]\n");
        s.put("bad/bad.cpp", "nonsense\n");
        fails(&s, &["debug", "-k"]);
        assert_eq!(there(&s), [true, true]);
    }

    #[test]
    fn stopping_leaves_no_old_one() {
        let s = space(SCRIPT);
        s.build(&["debug:pack"]);
        assert_eq!(there(&s), [true, true]);
        s.put("slow.sh", "echo started > $2/started; sleep 30; echo > $1/slow.cpp\n");
        let dir = s.dir.path().display().to_string();
        let slow = "[library.slow]\nsources = [\"{make}/slow.cpp\"]\n[command.make]\noutputs = [\"slow.cpp\"]\n";
        s.put("slow/robin.toml", &format!("{slow}run = [\"{{sh}}\", \"slow.sh\", \"{{out}}\", {dir:?}]\n"));
        s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"slow\"]\n");
        stop_once_started(&s, &mut s.command(&["debug:pack"]));
        assert_eq!(there(&s), [false, false]);
    }

    /// Runs `command`, and stops it once there is a file `started` beside the workspace.
    fn stop_once_started(s: &Space, command: &mut Command) {
        let mut child = command.spawn().unwrap();
        let begun = Instant::now();
        while !s.dir.path().join("started").exists() {
            assert!(begun.elapsed() < Duration::from_secs(60), "it never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the child has not been waited for, so the number is still its own.
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        assert_eq!(child.wait().unwrap().code(), Some(130));
    }

    #[test]
    fn stopping_its_command_leaves_nothing() {
        let s = space(SCRIPT);
        s.build(&["debug:pack"]);
        let dir = s.dir.path().display().to_string();
        s.put("pack.sh", &format!("{SCRIPT}echo > '{dir}/started'\nsleep 30\n"));
        stop_once_started(&s, &mut s.command(&["debug:pack"]));
        assert_eq!(there(&s), [false, false]);
    }

    /// Makes `prog` need a dependency that is not there yet.
    fn with_dependency(s: &Space) {
        let fetch = format!("[fetch.dep]\nurl = \"https://localhost/a\"\nsha256 = \"{}\"\n", "0".repeat(64));
        s.put("robin.toml", &format!("{}\n{fetch}manifest = \"dep.toml\"\n", s.read("robin.toml")));
        s.put("dep.toml", "[library.dep]\nsources = [\"a.cpp\"]\n");
        s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"dep\"]\n");
    }

    /// Runs Robin with another `curl`, which `script` is.
    fn with_curl(s: &Space, script: &str) -> Command {
        use std::os::unix::fs::PermissionsExt;
        s.put("../bin/curl", &format!("#!/bin/sh\n{script}"));
        let bin = s.root.join("../bin");
        std::fs::set_permissions(bin.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = s.command(&["debug:pack"]);
        command.env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()));
        command
    }

    #[test]
    fn a_failed_or_stopped_fetch_leaves_no_old_one() {
        let s = space(SCRIPT);
        s.build(&["debug"]);
        with_dependency(&s);
        let out = with_curl(&s, "exit 1\n").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains("cannot fetch `dep`"), "{}", stderr(&out));
        assert_eq!(there(&s), [false, false]);

        let s = space(SCRIPT);
        s.build(&["debug"]);
        with_dependency(&s);
        let dir = s.dir.path().display().to_string();
        stop_once_started(&s, &mut with_curl(&s, &format!("echo > '{dir}/started'\nexec sleep 30\n")));
        assert_eq!(there(&s), [false, false]);
    }

    /// The product `pack` with these outputs, and a script that writes them.
    fn writes(s: &Space, outputs: &[&str]) {
        s.put("pack/robin.toml", &super::pack(&format!("{outputs:?}")));
        let write = |file: &&str| format!("mkdir -p $(dirname $2/{file})\necho {file} > $2/{file}\n");
        s.put("pack.sh", &outputs.iter().map(write).collect::<String>());
    }

    #[test]
    fn a_file_can_become_a_folder_and_a_folder_a_file() {
        let s = space(SCRIPT);
        for outputs in [&["img/a", "img/b/c"][..], &["img"], &["img/a"], &["img"]] {
            writes(&s, outputs);
            s.build(&["debug:pack"]);
            for output in outputs {
                assert_eq!(s.read(&format!(".robin/out/debug/{output}")).trim(), *output);
            }
        }
        // What a program was can be a folder too.
        s.put("prog/robin.toml", "[executable.other]\nsources = [\"main.cpp\"]\n");
        writes(&s, &["prog/a"]);
        s.edit("pack/robin.toml", "{prog}", "{other}");
        s.build(&["debug:pack"]);
        assert_eq!(s.read(".robin/out/debug/prog/a").trim(), "prog/a");
    }

    #[test]
    fn a_failed_build_leaves_none_under_an_older_name() {
        for (first, good) in [(&["debug"][..], true), (&["debug", "-k"], false)] {
            let s = space(SCRIPT);
            if !good {
                s.put("bad/robin.toml", "[library.bad]\nsources = [\"bad.cpp\"]\n");
                s.put("bad/bad.cpp", "nonsense\n");
            }
            assert_eq!(s.try_build(first).status.success(), good);
            assert_eq!(there(&s), [true, true]);
            writes(&s, &["new.txt"]);
            s.put("prog/main.cpp", "int main() { return nothing; }\n");
            fails(&s, &["debug:pack"]);
            assert_eq!(there(&s), [false, false]);
        }
    }

    #[test]
    fn an_output_can_be_a_link_to_another() {
        for outputs in [["lib.so.1", "lib.so"], ["lib.so", "lib.so.1"]] {
            let s = space("echo lib > $2/lib.so.1\nln -s lib.so.1 $2/lib.so\n");
            s.put("pack/robin.toml", &super::pack(&format!("{outputs:?}")));
            s.build(&["debug:pack"]);
            for output in outputs {
                assert_eq!(s.read(&format!(".robin/out/debug/{output}")), "lib\n");
            }
        }
    }

    #[test]
    fn keep_going_makes_those_that_have_their_tools() {
        let s = space(SCRIPT);
        s.put("robin.toml", &format!("{}\n[tool.gone]\nfind = [\"no-such-tool\"]\n", s.read("robin.toml")));
        s.put("lost/robin.toml", "[product.lost]\nrun = [\"{gone}\", \"{out}\"]\noutputs = [\"lost\"]\n");
        let wanted = "lost/robin.toml: product `lost`: no program for `{gone}` on PATH";
        let said = fails(&s, &["debug"]);
        assert!(said.contains(wanted), "{said}");
        assert_eq!(there(&s), [false, false]);
        let said = fails(&s, &["debug", "-k"]);
        assert!(said.contains(wanted), "{said}");
        assert_eq!(there(&s), [true, true]);
    }

    #[test]
    fn a_program_without_a_table_is_looked_for_first_too() {
        for (program, why) in [("no-such-program", "`no-such-program` on PATH"), ("pack/none.sh", "`pack/none.sh`")] {
            let s = space(SCRIPT);
            s.edit("pack/robin.toml", "\"{sh}\"", &format!("{program:?}"));
            let said = fails(&s, &["debug:pack"]);
            assert!(said.contains(&format!("pack/robin.toml: product `pack`: there is no program {why}")), "{said}");
            assert!(!s.root.join(".robin/out/debug/prog").exists());
        }
    }

    #[test]
    fn two_runs_with_different_options_leave_one_whole_product() {
        let s = space("echo $1 > $2/pack.txt\nsleep 0.1\nmkdir $2/sub\necho $1 > $2/sub/size.txt\n");
        s.edit("pack/robin.toml", "{prog}", "{greeting}");
        for _ in 0..3 {
            let run = |word: &str| s.command(&["debug:pack", "--option", &format!("greeting={word}")]).spawn().unwrap();
            for mut run in [run("hello"), run("goodbye"), run("hello")] {
                assert!(run.wait().unwrap().success());
            }
            assert_eq!(s.read(".robin/out/debug/pack.txt"), s.read(".robin/out/debug/sub/size.txt"));
        }
    }

    #[test]
    fn a_mistake_leaves_the_old_one() {
        let s = space(SCRIPT);
        s.build(&["debug:pack"]);
        assert_eq!(s.try_build(&["debug:pack", "--option", "nope=1"]).status.code(), Some(2));
        assert_eq!(there(&s), [true, true]);
    }

    #[test]
    fn needs_all_of_its_outputs() {
        for script in ["echo > $2/pack.txt\n", "echo > $2/pack.txt\nmkdir -p $2/sub/size.txt\n"] {
            let s = space(script);
            let said = fails(&s, &["debug:pack"]);
            assert!(said.contains("product `pack` did not write `sub/size.txt`"), "{said}");
            assert_eq!(there(&s), [false, false]);
        }
    }

    #[test]
    fn shows_what_a_failed_one_says() {
        let s = space("echo to one\necho to two >&2\nexit 3\n");
        let said = fails(&s, &["debug:pack"]);
        for text in ["product pack failed (exit status: 3)", "to one", "to two"] {
            assert!(said.contains(text), "{said}");
        }
    }

    #[test]
    fn shows_what_a_good_one_says() {
        let s = space(&format!("{SCRIPT}echo to one\necho to two >&2\n"));
        let out = s.try_build(&["debug:pack"]);
        assert!(stderr(&out).contains("to one") && stderr(&out).contains("to two"), "{}", stderr(&out));
    }

    #[test]
    fn gets_the_users_environment() {
        let s = space(&format!("{SCRIPT}echo $THEIRS $OWN > $2/pack.txt\n"));
        s.put("pack/robin.toml", &format!("{PACK}env.OWN = \"{{greeting}}\"\n"));
        let out = s.command(&["debug:pack"]).env("THEIRS", "theirs").output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(s.read(".robin/out/debug/pack.txt"), "theirs hello\n");
    }

    #[test]
    fn goes_when_it_is_no_longer_declared() {
        let s = space(SCRIPT);
        s.build(&["debug"]);
        s.build(&["debug"]);
        assert_eq!(there(&s), [true, true]);
        s.put("pack/robin.toml", "");
        s.build(&["debug"]);
        assert_eq!(there(&s), [false, false]);
    }

    #[test]
    fn a_program_that_is_not_there_is_named() {
        let s = space(SCRIPT);
        s.edit("robin.toml", "find = [\"sh\"]", "find = [\"no-such-shell\"]");
        let said = fails(&s, &["debug:pack"]);
        assert!(said.contains("product `pack`: no program for `{sh}` on PATH"), "{said}");
        // Before the build, which may take long.
        assert!(!s.root.join(".robin/out/debug/prog").exists());
    }

    /// A product `image` that gets a link list, and what its script does.
    fn linked(script: &str) -> Space {
        let s =
            with("[product.image]\nrun = [\"{sh}\", \"image.sh\", \"{bundle}\", \"{out}\"]\noutputs = [\"image\"]\n");
        s.put("list/robin.toml", "[link_list.bundle]\ndeps = [\"text\"]\n");
        s.put("image.sh", script);
        s
    }

    #[test]
    fn gets_the_path_of_a_link_list() {
        let s = linked("echo $1 > $2/image\ncat $1 >> $2/image\n");
        s.build(&["debug:image", "--option", "greeting=goodbye"]);
        let text = s.read(".robin/out/debug/image");
        let (path, list) = text.split_once('\n').unwrap();
        let wanted = std::fs::canonicalize(&s.root).unwrap().join(".robin/out/debug/bundle.link.json");
        assert_eq!(Path::new(path), wanted);
        let list: serde_json::Value = serde_json::from_str(list).unwrap();
        assert_eq!(list["options"]["greeting"], "goodbye");
    }

    #[test]
    fn notices_a_list_that_changes_meanwhile() {
        let s = linked("echo > $2/image\nprintf ' ' >> $1\n");
        let said = fails(&s, &["debug:image"]);
        let wanted = "product `image`: another build changed `bundle` meanwhile; build again";
        assert!(said.contains(wanted), "{said}");
        assert!(!s.root.join(".robin/out/debug/image").exists());
    }

    #[test]
    fn two_runs_take_turns() {
        // Each fails if it finds that the other is at it.
        let s = linked("mkdir ../busy || exit 1\nsleep 0.3\nrmdir ../busy\necho > $2/image\n");
        s.build(&["debug:bundle"]);
        let runs: Vec<_> = (0..3).map(|_| s.command(&["debug:image"]).spawn().unwrap()).collect();
        for mut run in runs {
            assert!(run.wait().unwrap().success());
        }
        assert!(s.root.join(".robin/out/debug/image").exists());
    }
}
