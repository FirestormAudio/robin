//! Runs compilers and other tools.
use crate::{Error, Result, fail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Cmd {
    /// Absolute, or relative to `cwd`; the program is told this very path.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// All the child gets, besides PATH and what Windows programs cannot start without.
    pub env: BTreeMap<String, String>,
    pub long: Long,
}

/// How a program can take more arguments than fit on a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Long {
    /// Not at all, as far as Robin knows.
    Direct,
    /// From a file, named as `@file`.
    File,
    /// The same, after this argument.
    FileAfter(&'static str),
}

#[derive(Debug)]
pub struct Done {
    pub ok: bool,
    /// How it ended, in words.
    pub status: String,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The most memory it used at once.
    pub peak_bytes: u64,
}

/// The longest command line passed directly; Windows allows 32,767 characters.
const LONGEST: usize = 30_000;

/// Where PATH has the program `name`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let places = std::env::split_paths(&path).map(|f| f.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)));
    places.filter(|file| file.is_file()).find_map(|file| std::path::absolute(file).ok())
}

/// Runs `cmd` to the end. A long argument list goes through a file in `response_dir` if the program can read one.
pub fn run(cmd: &Cmd, response_dir: &Path) -> Result<Done> {
    let mut command = Command::new(cmd.cwd.join(&cmd.program));
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, &cmd.program);
    let mut response = None;
    let long = cmd.args.iter().map(|a| a.len() + 1).sum::<usize>() > LONGEST;
    if long && cmd.long != Long::Direct {
        let path = response_dir.join(format!("{}-{}.rsp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let text: Vec<String> = cmd.args.iter().map(|a| quote(a)).collect();
        if let Err(e) = std::fs::write(&path, text.join("\n")) {
            fail!("cannot write {}: {e}", path.display());
        }
        if let Long::FileAfter(first) = cmd.long {
            command.arg(first);
        }
        command.arg(format!("@{}", path.display()));
        response = Some(path);
    } else {
        command.args(&cmd.args);
    }
    command.current_dir(&cmd.cwd).env_clear();
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for name in ["PATH", "SystemRoot", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name).filter(|_| name == "PATH" || cfg!(windows)) {
            command.env(name, value);
        }
    }
    command.envs(&cmd.env);
    let done = system::run(command).map_err(|e| Error(format!("cannot run {}: {e}", cmd.program.display())));
    if let Some(path) = response {
        let _ = std::fs::remove_file(path);
    }
    done
}

/// How a program ended that ran under a time limit.
pub struct Ended {
    /// What went wrong, if anything did.
    pub problem: Option<String>,
    pub peak_bytes: u64,
}

/// Runs `cmd` with Robin's own environment and `cmd.env`, sending what it says to `stdout` and `stderr`. It has failed if it is
/// still running after `limit`, or leaves other processes behind, and then all of them are stopped.
pub fn watch(cmd: &Cmd, stdout: std::fs::File, stderr: std::fs::File, limit: Duration) -> Result<Ended> {
    let mut command = Command::new(cmd.cwd.join(&cmd.program));
    command.args(&cmd.args).current_dir(&cmd.cwd).envs(&cmd.env);
    let failed = |e| Error(format!("cannot run {}: {e}", cmd.program.display()));
    // Files, since a process that got away could keep a pipe open.
    command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    system::watch(command, limit).map_err(failed)
}

/// Starts a small process that stops whatever this one has started, should it be killed itself. Call it before there
/// is a second thread. On Windows, the system does this.
pub fn guard() {
    #[cfg(unix)]
    system::guard();
}

/// Stops everything `run` has started, and lets it start nothing more.
pub fn kill_all() {
    system::kill_all();
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// How compilers and archivers read an argument from a response file.
fn quote(arg: &str) -> String {
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Reads both pipes at once, since a child blocks when either is full.
fn drain(child: &mut Child) -> (Vec<u8>, Vec<u8>) {
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let mut bytes = Vec::new();
    let _ = child.stdout.take().expect("stdout is piped").read_to_end(&mut bytes);
    (bytes, errors.join().unwrap_or_default())
}

fn stopped() -> std::io::Error {
    std::io::Error::other("the build was stopped")
}

#[cfg(unix)]
mod system {
    use super::*;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::{LazyLock, OnceLock};
    use std::time::{Instant, SystemTime};

    /// The process groups now running, or None once `kill_all` has been called.
    static RUNNING: Mutex<Option<BTreeSet<i32>>> = Mutex::new(Some(BTreeSet::new()));

    /// Starts `command` as the leader of a group of its own, which `kill_all` knows of.
    fn start(command: &mut Command) -> std::io::Result<Child> {
        command.process_group(0);
        #[cfg(target_os = "linux")]
        // SAFETY: prctl is safe to call between fork and exec.
        unsafe {
            // If Robin itself is killed, its compilers go too.
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut running = RUNNING.lock().unwrap();
        let Some(running) = running.as_mut() else { return Err(stopped()) };
        let child = command.spawn()?;
        running.insert(child.id() as i32);
        tell_guard(child.id() as i32);
        Ok(child)
    }

    /// The guard's pipe. It ends when this process does, however that happens.
    static GUARD: OnceLock<i32> = OnceLock::new();

    /// What tells the tests of this run from everyone else's processes.
    static MARK: LazyLock<String> = LazyLock::new(|| {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        format!("{}-{since:x}", std::process::id())
    });

    /// Adds a group to those the guard has to stop, or takes it back if negative. Zero says that tests will run.
    fn tell_guard(group: i32) {
        if let Some(pipe) = GUARD.get() {
            let bytes = group.to_ne_bytes();
            // SAFETY: the buffer is as long as it says. So few bytes are written at once or not at all.
            unsafe { libc::write(*pipe, bytes.as_ptr().cast(), bytes.len()) };
        }
    }

    pub fn guard() {
        LazyLock::force(&MARK);
        // SAFETY: there is one thread, so the new process can go on as this one would. It never returns from here.
        unsafe {
            let mut ends = [0; 2];
            if libc::pipe(ends.as_mut_ptr()) != 0 {
                return;
            }
            let [read, write] = ends;
            // The programs we run must not keep it open.
            libc::fcntl(read, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(write, libc::F_SETFD, libc::FD_CLOEXEC);
            match libc::fork() {
                0 => {
                    libc::close(write);
                    // Ctrl-C is for the others, and nobody should wait for what we might print.
                    libc::setsid();
                    let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                    (0..3).for_each(|n| _ = libc::dup2(null, n));
                    keep_guard(read);
                    libc::_exit(0)
                }
                -1 => drop((libc::close(read), libc::close(write))),
                _ => {
                    libc::close(read);
                    let _ = GUARD.set(write);
                }
            }
        }
    }

    /// Notes the groups told to `pipe` until it ends, and then stops those left.
    fn keep_guard(pipe: i32) {
        let mut groups = BTreeSet::new();
        let mut tests = false;
        let mut bytes = [0; 4];
        loop {
            // SAFETY: the buffer is as long as it says.
            match unsafe { libc::read(pipe, bytes.as_mut_ptr().cast(), bytes.len()) } {
                4 => match i32::from_ne_bytes(bytes) {
                    0 => tests = true,
                    group if group > 0 => drop(groups.insert(group)),
                    group => drop(groups.remove(&-group)),
                },
                -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        for group in &groups {
            // SAFETY: Robin had not yet waited for the leaders of these when it ended.
            unsafe { libc::killpg(*group, libc::SIGKILL) };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = tests;
        #[cfg(target_os = "linux")]
        if tests {
            stop_marked(&format!("{TEST}={}.", *MARK));
        }
    }

    /// The variable that every test gets, whose value no other has. Its children have it too.
    const TEST: &str = "ROBIN_TEST";

    /// The processes that have a variable that starts with `mark`, whatever group they are in.
    #[cfg(target_os = "linux")]
    fn marked(mark: &str) -> Vec<i32> {
        let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        let pids = all.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
        pids.filter(|pid| has_mark(*pid, mark)).collect()
    }

    #[cfg(target_os = "linux")]
    fn has_mark(pid: i32, mark: &str) -> bool {
        let all = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        all.split(|b| *b == 0).any(|variable| variable.starts_with(mark.as_bytes()))
    }

    /// Stops the processes with `mark`, and those they start meanwhile.
    #[cfg(target_os = "linux")]
    fn stop_marked(mark: &str) {
        for _ in 0..100 {
            let found = marked(mark);
            if found.is_empty() {
                return;
            }
            for pid in found {
                // SAFETY: a descriptor stays with its process, so none that gets the number later is hit.
                unsafe {
                    let process = libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32;
                    if process >= 0 {
                        if has_mark(pid, mark) {
                            let none = std::ptr::null::<libc::siginfo_t>();
                            libc::syscall(libc::SYS_pidfd_send_signal, process, libc::SIGKILL, none, 0);
                        }
                        libc::close(process);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The processes that `pid` and its children have started, as far as those in between still run.
    #[cfg(target_os = "macos")]
    fn descendants(pid: i32) -> Vec<i32> {
        // SAFETY: each buffer is as long as it says, and the structure is valid when zeroed.
        let parents: Vec<(i32, i32)> = unsafe {
            let room = libc::proc_listallpids(std::ptr::null_mut(), 0).max(0) as usize + 64;
            let mut all = vec![0i32; room];
            let got = libc::proc_listallpids(all.as_mut_ptr().cast(), (room * 4) as i32).max(0) as usize;
            all.truncate(got);
            let parent = |pid: i32| {
                let mut info: libc::proc_bsdinfo = std::mem::zeroed();
                let size = std::mem::size_of_val(&info) as i32;
                let got = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
                (got == size).then_some((pid, info.pbi_ppid as i32))
            };
            all.into_iter().filter_map(parent).collect()
        };
        let mut found = vec![pid];
        let mut next = 0;
        while next < found.len() {
            let children = parents.iter().filter(|(_, parent)| *parent == found[next]).map(|(pid, _)| *pid);
            let new: Vec<i32> = children.filter(|pid| !found.contains(pid)).collect();
            found.extend(new);
            next += 1;
        }
        found.split_off(1)
    }

    fn forget(pid: i32) {
        tell_guard(-pid);
        if let Some(running) = RUNNING.lock().unwrap().as_mut() {
            running.remove(&pid);
        }
    }

    /// Whether `pid` has ended. It is not reaped, so that nothing else can get its number yet.
    fn has_ended(pid: i32, options: i32) -> bool {
        // SAFETY: it only writes to `info`, which is valid when zeroed.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            while libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT | options) < 0 {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return true;
                }
            }
            info.si_pid() != 0
        }
    }

    /// How `pid` ended, and the most memory it used.
    fn reap(pid: i32) -> std::io::Result<(std::process::ExitStatus, u64)> {
        // SAFETY: it only writes to the two variables passed in.
        let (status, usage) = unsafe {
            let (mut status, mut usage) = (0, std::mem::zeroed::<libc::rusage>());
            while libc::wait4(pid, &mut status, 0, &mut usage) < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            (std::process::ExitStatus::from_raw(status), usage)
        };
        let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
        Ok((status, usage.ru_maxrss as u64 * unit))
    }

    pub fn run(mut command: Command) -> std::io::Result<Done> {
        let mut child = start(&mut command)?;
        let pid = child.id() as i32;
        let (stdout, stderr) = drain(&mut child);
        // Forgotten before it is reaped, so that `kill_all` never signals a pid the system has given to someone else.
        has_ended(pid, 0);
        forget(pid);
        let (status, peak_bytes) = reap(pid)?;
        Ok(Done { ok: status.success(), status: status.to_string(), stdout, stderr, peak_bytes })
    }

    /// How long the processes a program has left behind get to end by themselves.
    const GRACE: Duration = Duration::from_millis(200);

    pub fn watch(mut command: Command, limit: Duration) -> std::io::Result<Ended> {
        // What a test leaves behind goes to Robin, which can then tell whether it has ended. Others may never ask:
        // in a container, the first process often does not.
        #[cfg(target_os = "linux")]
        // SAFETY: this only changes who gets orphans.
        unsafe {
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
        }
        // It ends with a point too, or the first test would take the tenth for its own.
        let mark = format!("{}.{}.", *MARK, NEXT.fetch_add(1, Ordering::Relaxed));
        command.env(TEST, &mark);
        // First, since we may be killed as soon as it runs.
        tell_guard(0);
        let begun = Instant::now();
        let pid = start(&mut command)?.id() as i32;
        let mut pause = Duration::from_micros(500);
        let mut late = false;
        while !has_ended(pid, libc::WNOHANG) {
            if begun.elapsed() >= limit {
                late = true;
                #[cfg(target_os = "macos")]
                let started = descendants(pid);
                // SAFETY: the group's leader is not reaped yet.
                unsafe { libc::killpg(pid, libc::SIGKILL) };
                #[cfg(target_os = "macos")]
                // SAFETY: these were just seen to run, and only a signal is sent.
                started.into_iter().for_each(|pid| _ = unsafe { libc::kill(pid, libc::SIGKILL) });
                has_ended(pid, 0);
                break;
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(10));
        }
        let reaped = reap(pid);
        // While any of the group is left, no other process can get its number.
        // SAFETY: the first only reaps those of the group that have ended, and signal 0 only asks whether any are left.
        let group = || unsafe {
            while libc::waitpid(-pid, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
            libc::killpg(pid, 0) == 0
        };
        #[cfg(target_os = "linux")]
        let mark = format!("{TEST}={mark}");
        #[cfg(target_os = "linux")]
        let others = || group() || !marked(&mark).is_empty();
        #[cfg(not(target_os = "linux"))]
        let others = group;
        let ended = Instant::now();
        while others() && ended.elapsed() < GRACE && !late {
            std::thread::sleep(Duration::from_millis(2));
        }
        let left = others();
        if left {
            if group() {
                // SAFETY: as above.
                unsafe { libc::killpg(pid, libc::SIGKILL) };
            }
            #[cfg(target_os = "linux")]
            stop_marked(&mark);
            let killed = Instant::now();
            while others() && killed.elapsed() < GRACE {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        forget(pid);
        let (status, peak_bytes) = reaped?;
        let problem = if late {
            Some(format!("still running after {} s", limit.as_secs()))
        } else if !status.success() {
            Some(status.to_string())
        } else {
            left.then(|| "it left processes running".to_string())
        };
        Ok(Ended { problem, peak_bytes })
    }

    pub fn kill_all() {
        for group in RUNNING.lock().unwrap().take().unwrap_or_default() {
            // SAFETY: these are groups we made, whose leaders are not reaped yet.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        /// Lets a process that was created suspended run.
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    /// The jobs now running, or None once `kill_all` has been called.
    static RUNNING: Mutex<Option<BTreeSet<usize>>> = Mutex::new(Some(BTreeSet::new()));

    /// A job whose processes end when its last handle closes, which Windows does even if Robin is killed.
    fn job() -> std::io::Result<HANDLE> {
        // SAFETY: the structure is plain data, valid when zeroed, and its size is passed with it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&limits) as u32;
            if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) == 0 {
                let e = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(e);
            }
            Ok(job)
        }
    }

    pub fn run(mut command: Command) -> std::io::Result<Done> {
        let (mut child, job) = {
            let mut running = RUNNING.lock().unwrap();
            let Some(running) = running.as_mut() else { return Err(stopped()) };
            let job = job()?;
            // It starts once it is in the job, so that all it starts itself is there too.
            let mut child = command.creation_flags(CREATE_SUSPENDED).spawn().inspect_err(|_| {
                // SAFETY: we own `job`, and nothing else has it yet.
                unsafe { CloseHandle(job) };
            })?;
            // SAFETY: both handles are open.
            let started = unsafe {
                let process = child.as_raw_handle() as HANDLE;
                AssignProcessToJobObject(job, process) != 0 && NtResumeProcess(process) >= 0
            };
            if !started {
                let e = std::io::Error::last_os_error();
                let _ = child.kill().and_then(|()| child.wait());
                // SAFETY: as above.
                unsafe { CloseHandle(job) };
                return Err(e);
            }
            running.insert(job as usize);
            (child, job)
        };
        let (stdout, stderr) = drain(&mut child);
        let status = child.wait();
        if let Some(running) = RUNNING.lock().unwrap().as_mut() {
            running.remove(&(job as usize));
        }
        // SAFETY: `job` is open until the end of this block, and the structure's size is passed with it.
        let peak_bytes = unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            let size = std::mem::size_of_val(&limits) as u32;
            let info = (&raw mut limits).cast();
            QueryInformationJobObject(job, JobObjectExtendedLimitInformation, info, size, std::ptr::null_mut());
            CloseHandle(job);
            limits.PeakJobMemoryUsed as u64
        };
        let status = status?;
        Ok(Done { ok: status.success(), status: status.to_string(), stdout, stderr, peak_bytes })
    }

    pub fn watch(_: Command, _: Duration) -> std::io::Result<Ended> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    pub fn kill_all() {
        for job in RUNNING.lock().unwrap().take().unwrap_or_default() {
            // SAFETY: a job leaves RUNNING before its handle closes.
            unsafe { TerminateJobObject(job as HANDLE, 1) };
        }
    }
}
