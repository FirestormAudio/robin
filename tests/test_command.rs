//! `robin test`. Robin only cross-compiles on Windows, so there is nothing to run there.
#![cfg(unix)]
mod common;
use common::{Space, stderr};
use std::process::Output;
use std::time::{Duration, Instant};

const PROGRAM: &str = r#"
#include <chrono>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <string>
#include <thread>
#include <unistd.h>

using namespace std::chrono_literals;

int main(int argc, char** argv) {
	std::string what = argc > 1 ? argv[1] : "pass";
	if (what == "pass") {
		std::puts("all is well");
		return 0;
	}
	if (what == "fail") {
		std::puts("expected 5, got <6> & more");
		std::fflush(stdout);
		std::fputs("said on stderr\n", stderr);
		return 3;
	}
	if (what == "break") {
		// As a build that finishes meanwhile might.
		std::filesystem::remove(".robin/out/debug/tester");
		std::ofstream(".robin/out/debug/tester").put('x');
		return 0;
	}
	if (what == "crash") {
		std::raise(SIGSEGV);
	}
	if (what == "env") {
		const char* value = std::getenv("GREETING");
		return value && std::strcmp(value, "hello") == 0 && std::filesystem::exists("robin.toml") ? 0 : 1;
	}
	if (what == "share") {
		// How many run at once, counted by their files.
		std::string own = std::string("running/") + std::to_string(getpid());
		std::ofstream(own).put('x');
		std::this_thread::sleep_for(100ms);
		auto all = std::distance(std::filesystem::directory_iterator("running"), {});
		std::filesystem::remove(own);
		return all > 2;
	}
	if (what == "orphan") {
		if (fork() == 0) {
			_exit(0);
		}
		std::this_thread::sleep_for(50ms);
		return 0;
	}
	// `hang` and `escape` wait for their child, and `leave` does not. Some have a session of their own.
	if (fork() == 0) {
		if (what == "daemon" || what == "escape") {
			setsid();
		}
		std::ofstream("child") << getpid() << std::flush;
		std::this_thread::sleep_for(what == "daemon" ? 60s : 100s);
		return 0;
	}
	while (!std::filesystem::exists("child") || std::filesystem::file_size("child") == 0) {
		std::this_thread::sleep_for(1ms);
	}
	std::this_thread::sleep_for(what == "hang" || what == "escape" ? 100s : 0s);
}
"#;

/// The fixture with a program `tester`, and `tests` in its robin.toml.
fn space(tests: &str) -> Space {
    let s = Space::small();
    let program = "[executable.tester]\nsources = [\"main.cpp\"]\n";
    s.put("checks/robin.toml", &format!("{program}{tests}"));
    s.put("checks/main.cpp", PROGRAM);
    s
}

fn test(what: &str) -> String {
    format!("[test.{what}]\nrun = \"tester\"\nargs = [\"{what}\"]\n")
}

fn run(s: &Space, args: &[&str]) -> Output {
    command(s, args).output().unwrap()
}

fn command(s: &Space, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["test", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache);
    command
}

fn passes(s: &Space, args: &[&str]) -> String {
    let out = run(s, args);
    assert!(out.status.success(), "{}", stderr(&out));
    stderr(&out)
}

fn fails(s: &Space, args: &[&str]) -> String {
    let out = run(s, args);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    stderr(&out)
}

/// Whether the child that a test started has ended soon. In a container, nothing may ever reap it.
fn child_is_gone(s: &Space) -> bool {
    let pid: i32 = s.read("child").parse().unwrap();
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_secs(2) {
        let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let zombie = state.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z'));
        // SAFETY: signal 0 only asks whether the process is there.
        if zombie || unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn builds_and_runs_tests() {
    let s = space(&format!("{}{}env = {{ GREETING = \"{{greeting}}\" }}\n", test("pass"), test("env")));
    let said = passes(&s, &["debug"]);
    assert!(said.contains("2 tests passed"), "{said}");
    assert!(!said.contains("all is well"), "{said}");
    assert!(passes(&s, &["debug", "-v"]).contains("all is well"));
    // Only what the tests need is built.
    assert!(!s.root.join(".robin/out/debug/libtext.a").exists());
    // The next run builds nothing, but runs them again.
    let said = passes(&s, &["debug"]);
    assert!(said.contains(" 0 actions run") && said.contains("2 tests passed"), "{said}");
}

#[test]
fn a_failed_build_runs_no_tests() {
    let s = space(&test("pass"));
    s.put("checks/main.cpp", "int main() { return nonsense; }\n");
    let said = fails(&s, &["debug"]);
    assert!(said.contains("nonsense") && !said.contains("tests"), "{said}");
}

#[test]
fn a_build_meanwhile_does_not_change_what_is_tested() {
    let s = space(&(test("break") + &test("pass")));
    passes(&s, &["debug", "-j", "1"]);
}

#[test]
fn failure_shows_output_and_exits_1() {
    let s = space(&format!("{}{}", test("pass"), test("fail")));
    let said = fails(&s, &["debug"]);
    assert!(said.contains("test fail failed (exit status: 3)"), "{said}");
    assert!(said.contains("expected 5, got <6> & more\nsaid on stderr"), "{said}");
    assert!(said.contains("1 of 2 tests failed: fail"), "{said}");
}

#[test]
fn crash_names_the_signal() {
    let s = space(&test("crash"));
    assert!(fails(&s, &["debug"]).contains("SIGSEGV"));
}

#[test]
fn timeout_stops_the_whole_tree() {
    let s = space(&format!("{}timeout = 1\n", test("hang")));
    let begun = Instant::now();
    let said = fails(&s, &["debug"]);
    assert!(said.contains("test hang failed (still running after 1 s)"), "{said}");
    assert!(begun.elapsed() < Duration::from_secs(60));
    assert!(child_is_gone(&s));
}

/// In a container, orphans often go to a process that never asks how they ended, and stay as zombies.
#[cfg(target_os = "linux")]
#[test]
fn a_finished_orphan_was_not_left_behind() {
    // SAFETY: this only makes orphans this process's children.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
    let s = space(&test("orphan"));
    let said = passes(&s, &["debug"]);
    assert!(said.contains("1 test passed"), "{said}");
}

#[test]
fn leaving_a_process_behind_is_a_failure() {
    let s = space(&test("leave"));
    let said = fails(&s, &["debug"]);
    assert!(said.contains("left processes running"), "{said}");
    assert!(child_is_gone(&s));
}

#[test]
fn a_child_with_its_own_session_is_stopped_at_a_timeout() {
    // Long enough for a busy computer to start the child.
    let s = space(&format!("{}timeout = 5\n", test("escape")));
    assert!(fails(&s, &["debug"]).contains("still running after 5 s"));
    assert!(child_is_gone(&s));
}

#[test]
fn a_process_of_its_own_session_does_not_hold_the_run_up() {
    let s = space(&test("daemon"));
    s.build(&["debug:tester"]);
    let begun = Instant::now();
    if cfg!(target_os = "linux") {
        assert!(fails(&s, &["debug"]).contains("left processes running"));
        assert!(child_is_gone(&s));
    } else {
        passes(&s, &["debug"]);
    }
    assert!(begun.elapsed() < Duration::from_secs(30), "{:?}", begun.elapsed());
}

#[test]
fn filters_and_labels_choose_tests() {
    let labelled = |name: &str, labels: &str| format!("[test.{name}]\nrun = \"tester\"\nlabels = [{labels}]\n");
    let s =
        space(&[labelled("one", "\"fast\""), labelled("two", "\"fast\", \"dsp\""), labelled("onetwo", "")].concat());
    for (args, count) in [
        (&["debug"][..], "3 tests"),
        (&["debug", "one"], "2 tests"),
        (&["debug", "one*"], "2 tests"),
        (&["debug", "*two"], "2 tests"),
        (&["debug", "two", "onetwo"], "2 tests"),
        (&["debug", "--label", "fast"], "2 tests"),
        (&["debug", "--label", "fast", "--exclude-label", "dsp"], "1 test "),
        (&["debug", "one", "--label", "fast"], "1 test "),
    ] {
        let said = passes(&s, args);
        assert!(said.contains(count), "{args:?}: {said}");
    }
}

#[test]
fn filter_matching_nothing_is_an_error() {
    let s = space(&test("pass"));
    for (args, name) in [(["debug", "other"], "`other`"), (["debug", "--label=slow"], "`slow`")] {
        let out = run(&s, &args);
        assert_eq!(out.status.code(), Some(2));
        assert!(stderr(&out).contains(name), "{}", stderr(&out));
    }
    let none = Space::small();
    assert_eq!(run(&none, &["debug"]).status.code(), Some(2));
}

#[test]
fn a_test_of_something_that_does_not_run_is_refused() {
    let s = space("[test.wrong]\nrun = \"text\"\n");
    let out = run(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("checks/robin.toml: test `wrong`: there is no executable or tool `text`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn junit_lists_every_test() {
    let s = space(&format!("{}{}", test("pass"), test("fail")));
    let file = s.dir.path().join("results.xml");
    fails(&s, &["debug", "--junit", file.to_str().unwrap()]);
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("<testsuite name=\"debug\" tests=\"2\" failures=\"1\""), "{text}");
    assert!(text.contains("<testcase name=\"pass\"") && text.contains("<testcase name=\"fail\""), "{text}");
    assert!(text.contains("<failure message=\"exit status: 3\">expected 5, got &lt;6&gt; &amp; more"), "{text}");
}

#[test]
fn tests_share_the_core_limit() {
    let tests: String = (0..6).map(|n| format!("[test.t{n}]\nrun = \"tester\"\nargs = [\"share\"]\n")).collect();
    let s = space(&tests);
    std::fs::create_dir(s.root.join("running")).unwrap();
    s.build(&["debug:tester"]);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let out = command(&s, &["debug"]).env("ROBIN_CORES", "2").output().unwrap();
                assert!(out.status.success(), "{}", stderr(&out));
            });
        }
    });
}

#[test]
fn a_timeout_of_nothing_is_refused() {
    let s = space(&format!("{}timeout = 0\n", test("pass")));
    let out = run(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("checks/robin.toml: test `pass`: `timeout`"), "{}", stderr(&out));
}

/// Starts the test `what`, and gives Robin a signal once the test's child runs.
fn stopped_by(what: &str, signal: i32) -> (Space, std::process::ExitStatus) {
    let s = space(&test(what));
    let mut robin = command(&s, &["debug"]).spawn().unwrap();
    while !std::fs::read_to_string(s.root.join("child")).is_ok_and(|text| !text.is_empty()) {
        assert!(robin.try_wait().unwrap().is_none(), "it ended early");
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: it only sends a signal, to a child we have not waited for.
    unsafe { libc::kill(robin.id() as i32, signal) };
    let status = robin.wait().unwrap();
    (s, status)
}

#[test]
fn ctrl_c_stops_the_tests() {
    let (s, status) = stopped_by("hang", libc::SIGINT);
    assert_eq!(status.code(), Some(130));
    assert!(child_is_gone(&s));
}

#[test]
fn tests_do_not_outlive_a_killed_robin() {
    let (s, _) = stopped_by("hang", libc::SIGKILL);
    assert!(child_is_gone(&s));
    if cfg!(target_os = "linux") {
        let (s, _) = stopped_by("escape", libc::SIGKILL);
        assert!(child_is_gone(&s));
    }
}

#[test]
fn a_test_writes_its_output_to_a_file() {
    let s = space(&format!("{}output = \"said/pass.txt\"\n", test("pass")));
    passes(&s, &["debug"]);
    assert_eq!(s.read(".robin/out/debug/said/pass.txt"), "all is well\n");
    // A build does not take it for something it need not keep.
    s.build(&["debug"]);
    assert!(s.root.join(".robin/out/debug/said/pass.txt").exists());
    s.edit("checks/robin.toml", "[test.pass]", "[test.other]");
    s.edit("checks/robin.toml", "output = \"said/pass.txt\"", "");
    s.build(&["debug"]);
    assert!(!s.root.join(".robin/out/debug/said").exists());
}

#[test]
fn an_output_with_a_new_name_replaces_the_old_file() {
    // The test has the name of its program, whose own file has to stay.
    let named = test("pass").replace("[test.pass]", "[test.tester]");
    let s = space(&format!("{named}output = \"said/pass.txt\"\n"));
    passes(&s, &["debug"]);
    s.edit("checks/robin.toml", "said/pass.txt", "heard.txt");
    passes(&s, &["debug"]);
    assert_eq!(s.read(".robin/out/debug/heard.txt"), "all is well\n");
    assert!(!s.root.join(".robin/out/debug/said").exists());
    s.edit("checks/robin.toml", "output = \"heard.txt\"", "");
    s.build(&["debug"]);
    assert!(!s.root.join(".robin/out/debug/heard.txt").exists());
    assert!(s.root.join(".robin/out/debug/tester").exists());
}

#[test]
fn a_failed_test_leaves_no_output_file() {
    let s = space(&format!("{}output = \"said.txt\"\n", test("pass")));
    passes(&s, &["debug"]);
    s.edit("checks/robin.toml", "args = [\"pass\"]", "args = [\"fail\"]");
    let said = fails(&s, &["debug"]);
    assert!(said.contains("expected 5") && said.contains("said on stderr"), "{said}");
    assert!(!s.root.join(".robin/out/debug/said.txt").exists());
    s.edit("checks/robin.toml", "args = [\"fail\"]", "args = [\"hang\"]\ntimeout = 1");
    fails(&s, &["debug"]);
    assert!(!s.root.join(".robin/out/debug/said.txt").exists());
}

#[test]
fn an_output_that_is_something_elses_is_refused() {
    let with = |what: &str, output: &str| format!("{}output = \"{output}\"\n", test(what));
    for (tests, wanted) in [
        (with("pass", "a.txt") + &with("env", "./a.txt"), "`a.txt` is an output of test `env` too"),
        (with("pass", "tester"), "`tester` is the output of executable `tester`"),
        (with("pass", "libtext.a"), "`libtext.a` is the output of library `text`"),
        (with("pass", "a") + &with("env", "a/b.txt"), "`a/b.txt` is inside `a`, which is an output of test `pass`"),
        (with("pass", "a/b/c.txt") + &with("env", "a"), "`a/b/c.txt` is inside `a`, which is an output of test `env`"),
        (with("pass", "tester/a.txt"), "`tester/a.txt` is inside `tester`, which is the output of executable `tester`"),
        (with("pass", "../a.txt"), "`../a.txt` leaves the folder of outputs"),
        (with("pass", "/a.txt"), "`/a.txt` leaves the folder of outputs"),
    ] {
        let out = run(&space(&tests), &["debug"]);
        assert_eq!(out.status.code(), Some(2));
        assert!(stderr(&out).contains(wanted), "{wanted}: {}", stderr(&out));
    }
}

const SCRIPT: &str = "[test.script]\nrun = \"shell\"\nargs = [\"checks/script.sh\"]\n";

#[test]
fn a_test_can_run_a_tool() {
    let s = space(&format!("{SCRIPT}{}", test("pass")));
    s.edit("robin.toml", "[option.greeting]", "[tool.shell]\nfind = [\"no-such-shell\", \"sh\"]\n\n[option.greeting]");
    s.put("checks/script.sh", "echo it runs; test -f robin.toml\n");
    // It needs nothing of the workspace.
    let said = passes(&s, &["debug", "script", "-v"]);
    assert!(said.contains("it runs") && said.contains(" 0 actions run"), "{said}");
    assert!(passes(&s, &["debug"]).contains("2 tests passed"));
}

#[test]
fn a_missing_tool_is_named() {
    let s = space(&format!("{SCRIPT}{}", test("pass")));
    s.edit("robin.toml", "[option.greeting]", "[tool.shell]\nfind = [\"no-such-shell\"]\n\n[option.greeting]");
    let said = fails(&s, &["debug"]);
    assert!(said.contains("test `script`") && said.contains("no-such-shell"), "{said}");
    passes(&s, &["debug", "pass"]);
}

/// The space with an emulator, which gets the words of `emulator` before the program.
fn emulated(tests: &str, emulator: &str) -> Space {
    let s = space(tests);
    let platform = "[platform.host]\n";
    assert!(s.read("robin.toml").contains(platform), "{}", s.read("robin.toml"));
    s.edit("robin.toml", platform, &format!("{platform}emulator = {emulator}\n"));
    s
}

#[test]
fn programs_run_through_the_emulator_of_their_platform() {
    let s = emulated(&test("env"), "[\"env\", \"GREETING=hello\"]");
    passes(&s, &["debug"]);
    s.edit("robin.toml", "GREETING=hello", "GREETING=bye");
    fails(&s, &["debug"]);
}

#[test]
fn a_tool_runs_without_the_emulator() {
    let s = emulated(
        "[test.tool]\nrun = \"shell\"\nargs = [\"-c\", \"test -z \\\"$GREETING\\\"\"]\n",
        "[\"env\", \"GREETING=hello\"]",
    );
    s.put("robin.toml", &format!("{}\n[tool.shell]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    passes(&s, &["debug"]);
}

/// With one that stays there while the program runs, as qemu does.
#[test]
fn an_emulator_changes_nothing_about_failures() {
    let emulator = "[\"sh\", \"-c\", \"\\\"$@\\\"; exit $?\", \"sh\"]";
    let s = emulated(&(test("pass") + &test("fail")), emulator);
    let said = fails(&s, &["debug"]);
    assert!(said.contains("test fail failed (exit status: 3)") && said.contains("said on stderr"), "{said}");
    assert!(said.contains("1 of 2 tests failed: fail"), "{said}");

    let s = emulated(&format!("{}timeout = 1\n", test("hang")), emulator);
    assert!(fails(&s, &["debug"]).contains("still running after 1 s"));
    assert!(child_is_gone(&s));

    let s = emulated(&test("leave"), emulator);
    assert!(fails(&s, &["debug"]).contains("left processes running"));
    assert!(child_is_gone(&s));
}

#[test]
fn a_missing_emulator_is_named_before_anything_is_built() {
    let s = emulated(&test("pass"), "[\"no-such-emulator\", \"-L\"]");
    let said = fails(&s, &["debug"]);
    assert!(said.contains("platform `host`") && said.contains("no-such-emulator"), "{said}");
    assert!(!s.root.join(".robin/out/debug/tester").exists());
    // It takes none to build.
    s.build(&["debug:tester"]);
}

const SHELL: &str = "\n[tool.shell]\nfind = [\"sh\"]\n[tool.lister]\nfind = [\"ls\"]\n";

/// Runs `script` with the tool `shell`.
fn script(script: &str, more: &str) -> String {
    format!("[test.script]\nrun = \"shell\"\nargs = [\"-c\", '{script}', \"sh\", \"{{tester}}\"]\n{more}")
}

#[test]
fn arguments_can_name_programs_and_tools() {
    let s = space(&script("\"$1\" pass && \"$LISTER\" \"$1\"", "env = { LISTER = \"{lister}\" }\n"));
    s.put("robin.toml", &(s.read("robin.toml") + SHELL));
    // It is built for the test, though no test runs it.
    passes(&s, &["debug"]);
    s.edit("checks/main.cpp", "return 0;", "return 7;");
    fails(&s, &["debug"]);
}

/// The script gets the program itself, for whatever it wants to do with it.
#[test]
fn a_named_program_needs_no_emulator() {
    let s = emulated(&script("\"$1\" pass", ""), "[\"no-such-emulator\"]");
    s.put("robin.toml", &(s.read("robin.toml") + SHELL));
    passes(&s, &["debug"]);
}

#[test]
fn arguments_cannot_name_what_is_not_there() {
    let s = space(&script("true", ""));
    s.put("robin.toml", &(s.read("robin.toml") + SHELL));
    let refused = |what: &str| {
        let out = run(&s, &["debug"]);
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert!(stderr(&out).contains("test `script`") && stderr(&out).contains(what), "{}", stderr(&out));
    };
    s.edit("checks/robin.toml", "{tester}", "{text}");
    refused("nothing is called `{text}`");
    s.edit("checks/robin.toml", "{text}", "{tester}");
    s.edit("checks/robin.toml", "sources", "only = [\"release\"]\nsources");
    refused("`tester` is not in the build `debug`");
}

#[test]
fn keep_going_runs_the_tests_that_were_built() {
    let s = space(&test("pass"));
    s.put("bad/robin.toml", "[executable.bad]\nsources = [\"bad.cpp\"]\n\n[test.unbuilt]\nrun = \"bad\"\n");
    s.put("bad/bad.cpp", "int main() { return nonsense; }\n");
    let junit = s.dir.path().join("results.xml");
    let args = ["debug", "--junit", junit.to_str().unwrap()];
    assert!(!fails(&s, &args).contains("1 of 2 tests failed"));
    let said = fails(&s, &[&args[..], &["-k"]].concat());
    assert!(said.contains("nonsense") && said.contains("1 of 2 tests failed: unbuilt"), "{said}");
    let text = std::fs::read_to_string(junit).unwrap();
    assert!(text.contains("tests=\"2\" failures=\"1\"") && text.contains("`bad` was not built"), "{text}");
}

/// Two programs: `voice_specs` with two tests, and `other_specs` with one that is named like the first program.
fn named() -> Space {
    let s = Space::small();
    s.put(
        "checks/robin.toml",
        "[executable.voice_specs]\nsources = [\"main.cpp\"]\n[executable.other_specs]\nsources = [\"main.cpp\"]\n\
         [test.voice_spec]\nrun = \"voice_specs\"\n[test.pool_spec]\nrun = \"voice_specs\"\n\
         [test.voice_specs_twin]\nrun = \"other_specs\"\n",
    );
    s.put("checks/main.cpp", "int main() {}\n");
    s
}

#[test]
fn a_programs_name_takes_its_tests() {
    let s = named();
    let ran = |filters: &[&str]| {
        let file = s.dir.path().join("results.xml");
        passes(&s, &[&["debug", "--junit", file.to_str().unwrap()], filters].concat());
        let report = std::fs::read_to_string(file).unwrap();
        let names = ["pool_spec", "voice_spec", "voice_specs_twin"];
        names.into_iter().filter(|name| report.contains(&format!("name=\"{name}\""))).collect::<Vec<_>>()
    };
    assert_eq!(ran(&["voice_specs"]), ["pool_spec", "voice_spec", "voice_specs_twin"]);
    assert_eq!(ran(&["other_specs"]), ["voice_specs_twin"]);
    assert_eq!(ran(&["voice"]), ["voice_spec", "voice_specs_twin"]);
    assert_eq!(ran(&["specs"]), ["voice_specs_twin"]);
    assert_eq!(ran(&["voice_s*c"]), ["voice_spec"]);
}

#[test]
fn a_wrong_name_gets_close_ones() {
    let s = named();
    let refused = |filter: &str| {
        let out = run(&s, &["debug", filter]);
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        stderr(&out)
    };
    let said = refused("voice_spce");
    assert!(
        said.contains(
            "there is no test like `voice_spce` (did you mean `voice_spec`, `voice_specs` or `voice_specs_twin`?)"
        ),
        "{said}"
    );
    let said = refused("pol_spec");
    assert!(said.contains("there is no test like `pol_spec` (did you mean `pool_spec`?)"), "{said}");
    // Only the whole name of a program takes its tests, so those that contain it come first.
    let said = refused("her");
    assert!(said.contains("(did you mean `other_specs`?)"), "{said}");
    let said = refused("zzz");
    assert!(said.contains("there is no test like `zzz`") && !said.contains("did you mean"), "{said}");
}
