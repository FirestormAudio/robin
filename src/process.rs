//! Runs compilers and other tools.
use crate::{Error, Result, fail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone)]
pub struct Cmd {
    /// Absolute, or relative to `cwd`; the program is told this very path.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// All the child gets, besides PATH and what Windows programs cannot start without.
    pub env: BTreeMap<String, String>,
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

/// Runs `cmd` to the end. A long argument list goes through a file in `response_dir`.
pub fn run(cmd: &Cmd, response_dir: &Path) -> Result<Done> {
    let mut command = Command::new(cmd.cwd.join(&cmd.program));
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, &cmd.program);
    let mut response = None;
    if cmd.args.iter().map(|a| a.len() + 1).sum::<usize>() > LONGEST {
        let path = response_dir.join(format!("{}-{}.rsp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let text: Vec<String> = cmd.args.iter().map(|a| quote(a)).collect();
        if let Err(e) = std::fs::write(&path, text.join("\n")) {
            fail!("cannot write {}: {e}", path.display());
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

/// Stops everything `run` has started, and lets it start nothing more.
pub fn kill_all() {
    system::kill_all();
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// How clang and llvm-ar read an argument from a response file.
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

    /// The process groups now running, or None once `kill_all` has been called.
    static RUNNING: Mutex<Option<BTreeSet<i32>>> = Mutex::new(Some(BTreeSet::new()));

    pub fn run(mut command: Command) -> std::io::Result<Done> {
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
        let mut child = {
            let mut running = RUNNING.lock().unwrap();
            let Some(running) = running.as_mut() else { return Err(stopped()) };
            let child = command.spawn()?;
            running.insert(child.id() as i32);
            child
        };
        let pid = child.id() as i32;
        let (stdout, stderr) = drain(&mut child);
        // Wait without reaping, so that `kill_all` never signals a pid the system has given to someone else.
        // SAFETY: both calls only write to the structures passed in, which are valid when zeroed.
        let (status, usage) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            while libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {}
            if let Some(running) = RUNNING.lock().unwrap().as_mut() {
                running.remove(&pid);
            }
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
        Ok(Done {
            ok: status.success(),
            status: status.to_string(),
            stdout,
            stderr,
            peak_bytes: usage.ru_maxrss as u64 * unit,
        })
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
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::*;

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
            let child = command.spawn().inspect_err(|_| {
                // SAFETY: we own `job`, and nothing else has it yet.
                unsafe { CloseHandle(job) };
            })?;
            // SAFETY: both handles are open.
            unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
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

    pub fn kill_all() {
        for job in RUNNING.lock().unwrap().take().unwrap_or_default() {
            // SAFETY: a job leaves RUNNING before its handle closes.
            unsafe { TerminateJobObject(job as HANDLE, 1) };
        }
    }
}
