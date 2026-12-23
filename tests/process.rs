//! This program is both the tests and, with HELPER set, the child they run.
use robin::process::{Cmd, Done, Long, kill_all, run};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn main() {
    if let Ok(role) = std::env::var("HELPER") {
        return helper(&role);
    }
    let tests: &[(&str, fn())] = &[
        ("environment_is_cleared", environment_is_cleared),
        ("failure_is_reported", failure_is_reported),
        ("missing_program_is_named", missing_program_is_named),
        ("peak_memory_is_measured", peak_memory_is_measured),
        ("long_arguments_survive_a_response_file", long_arguments_survive_a_response_file),
        ("only_programs_that_read_response_files_get_one", only_programs_that_read_response_files_get_one),
        ("large_stdout_and_stderr_do_not_deadlock", large_stdout_and_stderr_do_not_deadlock),
        #[cfg(unix)]
        ("many_watched_at_once_leave_each_other_alone", many_watched_at_once_leave_each_other_alone),
        // Last: nothing can run after it.
        ("kill_all_stops_grandchildren", kill_all_stops_grandchildren),
    ];
    let mut failed = 0;
    for (name, test) in tests {
        let ok = std::panic::catch_unwind(test).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        failed += !ok as i32;
    }
    println!(
        "test result: {}. {} passed; {failed} failed;",
        if failed == 0 { "ok" } else { "FAILED" },
        tests.len() as i32 - failed
    );
    std::process::exit((failed != 0) as i32);
}

fn helper(role: &str) {
    let mut out = std::io::stdout().lock();
    match role {
        "env" => std::env::vars().for_each(|(k, v)| writeln!(out, "{k}={v}").unwrap()),
        "fail" => {
            eprintln!("sorry");
            std::process::exit(3);
        }
        "memory" => {
            let block = vec![1u8; 200 << 20];
            writeln!(out, "{}", block.iter().step_by(4096).map(|b| *b as u64).sum::<u64>()).unwrap();
        }
        "args" => {
            for arg in std::env::args().skip(1) {
                match arg.strip_prefix('@') {
                    Some(file) => unquote(&std::fs::read_to_string(file).unwrap())
                        .iter()
                        .for_each(|a| writeln!(out, "{a}").unwrap()),
                    None => writeln!(out, "{arg}").unwrap(),
                }
            }
        }
        "raw" => std::env::args().skip(1).for_each(|arg| writeln!(out, "{arg}").unwrap()),
        "loud" => {
            let line = [b'x'; 1024];
            for _ in 0..4096 {
                std::io::stderr().write_all(&line).unwrap();
            }
            for _ in 0..4096 {
                out.write_all(&line).unwrap();
            }
        }
        "parent" => {
            let marker = std::env::args().nth(1).unwrap();
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("HELPER", "child")
                .arg(marker)
                .status()
                .unwrap();
        }
        "child" => {
            let marker = std::env::args().nth(1).unwrap();
            for n in 0.. {
                std::fs::write(&marker, format!("{n}")).unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        _ => unreachable!(),
    }
}

/// GNU response file rules, as clang reads them.
fn unquote(text: &str) -> Vec<String> {
    let (mut args, mut arg, mut quoted) = (Vec::new(), None::<String>, false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => arg.get_or_insert_default().push(chars.next().unwrap()),
            '"' => {
                quoted = !quoted;
                arg.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => args.extend(arg.take()),
            c => arg.get_or_insert_default().push(c),
        }
    }
    args.extend(arg);
    args
}

fn start(role: &str, args: Vec<String>, dir: &Path) -> robin::Result<Done> {
    start_with(role, args, dir, Long::File)
}

fn start_with(role: &str, args: Vec<String>, dir: &Path, long: Long) -> robin::Result<Done> {
    let env = BTreeMap::from([("HELPER".to_string(), role.to_string())]);
    run(&Cmd { program: std::env::current_exe().unwrap(), args, cwd: dir.into(), env, long }, dir)
}

fn environment_is_cleared() {
    let dir = tempfile::tempdir().unwrap();
    assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
    let done = start("env", vec![], dir.path()).unwrap();
    let text = String::from_utf8(done.stdout).unwrap();
    let mut names: Vec<&str> = text.lines().filter_map(|l| l.split('=').next()).collect();
    names.retain(|n| !["SystemRoot", "SYSTEMROOT", "TEMP", "TMP"].contains(n) && !n.starts_with("__CF"));
    names.sort();
    assert_eq!(names, ["HELPER", "PATH"]);
}

fn failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let done = start("fail", vec![], dir.path()).unwrap();
    assert!(!done.ok && done.status.contains('3'), "{}", done.status);
    assert_eq!(String::from_utf8(done.stderr).unwrap().trim(), "sorry");
}

fn missing_program_is_named() {
    let program = "/no/such/tool".into();
    let cmd = Cmd { program, args: vec![], cwd: ".".into(), env: BTreeMap::new(), long: Long::Direct };
    assert!(run(&cmd, Path::new(".")).unwrap_err().to_string().contains("/no/such/tool"));
}

fn peak_memory_is_measured() {
    let dir = tempfile::tempdir().unwrap();
    let mb = start("memory", vec![], dir.path()).unwrap().peak_bytes >> 20;
    assert!((200..400).contains(&mb), "{mb} MB");
    let small = start("env", vec![], dir.path()).unwrap().peak_bytes >> 20;
    assert!(small < 100, "{small} MB");
}

fn long_arguments_survive_a_response_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut args: Vec<String> = (0..5000).map(|n| format!("argument-{n}")).collect();
    args.extend(["a b", "\"q\"", "back\\slash", "", "é#"].map(String::from));
    let done = start("args", args.clone(), dir.path()).unwrap();
    assert_eq!(String::from_utf8(done.stdout).unwrap().lines().collect::<Vec<_>>(), args);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the response file is removed");
}

fn only_programs_that_read_response_files_get_one() {
    let dir = tempfile::tempdir().unwrap();
    let args: Vec<String> = (0..5000).map(|n| format!("argument-{n}")).collect();
    let lines = |long: Long| -> robin::Result<Vec<String>> {
        let done = start_with("raw", args.clone(), dir.path(), long)?;
        Ok(String::from_utf8(done.stdout).unwrap().lines().map(String::from).collect())
    };
    let after = lines(Long::FileAfter("--first")).unwrap();
    assert!(after.len() == 2 && after[0] == "--first" && after[1].starts_with('@'), "{after:?}");
    // Windows allows no command line of that length.
    assert_eq!(lines(Long::Direct).ok(), cfg!(unix).then_some(args.clone()));
}

fn large_stdout_and_stderr_do_not_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let done = start("loud", vec![], dir.path()).unwrap();
    assert_eq!((done.stdout.len(), done.stderr.len()), (4 << 20, 4 << 20));
}

fn kill_all_stops_grandchildren() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let read = || {
        let mut text = String::new();
        std::fs::File::open(&marker).and_then(|mut f| f.read_to_string(&mut text)).ok();
        text
    };
    std::thread::scope(|s| {
        let running = s.spawn(|| start("parent", vec![marker.to_str().unwrap().into()], dir.path()));
        let begun = Instant::now();
        while read().is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        kill_all();
        assert!(!running.join().unwrap().is_ok_and(|d| d.ok));
    });
    std::thread::sleep(Duration::from_millis(50));
    let last = read();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(read(), last, "the grandchild is still writing");
    assert!(start("env", vec![], dir.path()).is_err(), "nothing starts after kill_all");
}

/// One that ends must not take another's processes for its own.
#[cfg(unix)]
fn many_watched_at_once_leave_each_other_alone() {
    let nap = |number: usize| {
        let seconds = if number.is_multiple_of(2) { "0.05" } else { "0.5" };
        let cmd = Cmd {
            program: "/bin/sleep".into(),
            args: vec![seconds.into()],
            cwd: "/".into(),
            env: Default::default(),
            long: Long::Direct,
        };
        let output = std::fs::File::options().write(true).open("/dev/null").unwrap();
        robin::process::watch(&cmd, output.try_clone().unwrap(), output, std::time::Duration::from_secs(20))
            .unwrap()
            .problem
    };
    let problems: Vec<_> = std::thread::scope(|scope| {
        let all: Vec<_> = (0..40).map(|number| scope.spawn(move || nap(number))).collect();
        all.into_iter().filter_map(|one| one.join().unwrap()).collect()
    });
    assert_eq!(problems, Vec::<String>::new());
}
