//! Kinds of targets that a workspace defines itself, in Starlark. A rule cannot read files, run programs or see the
//! environment: all it can do is describe files and targets, from the attributes a robin.toml gives it.
//!
//! Rules run in a process of their own, which can be stopped if one takes too long or too much memory.
mod interpreter;
mod memory;

use crate::{Error, Result, fail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

/// The argument that makes Robin the process that rules run in.
pub const ARGUMENT: &str = "__rules";
/// The interpreter counts steps, but one step can be a long one.
const LIMIT: Duration = Duration::from_secs(20);
const MEMORY: usize = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    Text,
    List,
    Source,
    Sources,
    Folders,
    Targets,
    Option,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attribute {
    pub kind: Type,
    /// What it is if not given; without one, it has to be.
    pub default: Option<Json>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub attributes: BTreeMap<String, Attribute>,
    /// Patterns of files that some target has to have as a source.
    pub must_be_claimed: Vec<String>,
}

/// What a rule described.
#[derive(Default, Debug, Serialize, Deserialize)]
pub struct Made {
    /// Files to write, by their paths from the root.
    pub files: BTreeMap<String, String>,
    /// The settings of its targets, as a robin.toml would have them: by kind, then by name.
    pub targets: toml::Table,
}

/// What the other process is asked first.
#[derive(Serialize, Deserialize)]
struct Load {
    root: PathBuf,
    files: Vec<String>,
}

/// What it is asked from then on: what a rule makes of a target.
#[derive(Serialize, Deserialize)]
pub struct Call {
    pub rule: String,
    pub name: String,
    /// The folder of its robin.toml.
    pub folder: String,
    pub attributes: serde_json::Map<String, Json>,
    /// Those of the attributes that name an option.
    pub options: Vec<String>,
}

/// The rules of a workspace, and the process that they run in.
pub struct Rules {
    pub all: BTreeMap<String, Rule>,
    process: Process,
}

impl Rules {
    /// The rules in `files`, whose paths are from the root.
    pub fn load(root: &Path, files: &[String]) -> Result<Rules> {
        let mut process = Process::start().map_err(|e| Error(format!("cannot start what runs rules: {e}")))?;
        let all = process.ask(&Load { root: root.into(), files: files.into() }).map_err(|e| {
            // If the process ended, nothing says where.
            let named = files.iter().any(|file| e.0.contains(file.as_str()));
            if named { e } else { Error(format!("{}: {e}", files.join(", "))) }
        })?;
        Ok(Rules { all, process })
    }

    pub fn call(&mut self, call: &Call) -> Result<Made> {
        self.process.ask(call)
    }
}

struct Process {
    child: Child,
    input: ChildStdin,
    /// The lines it answers.
    answers: Receiver<String>,
}

impl Process {
    fn start() -> std::io::Result<Process> {
        let mut command = Command::new(std::env::current_exe()?);
        // What rules print goes to the terminal.
        command.arg(ARGUMENT).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped());
        if let Some(root) = std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
            command.env("SystemRoot", root);
        }
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("stdin is piped");
        let output = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let (send, answers) = channel();
        std::thread::spawn(move || output.lines().map_while(|line| line.ok()).try_for_each(|line| send.send(line)));
        Ok(Process { child, input, answers })
    }

    fn ask<T: DeserializeOwned>(&mut self, question: &impl Serialize) -> Result<T> {
        let question = serde_json::to_string(question).map_err(|e| Error(e.to_string()))?;
        // If it is no longer there, no answer comes either.
        let _ = writeln!(self.input, "{question}").and_then(|()| self.input.flush());
        match self.answers.recv_timeout(LIMIT) {
            Ok(answer) => {
                let answer: std::result::Result<T, String> =
                    serde_json::from_str(&answer).map_err(|e| Error(format!("cannot read what a rule made: {e}")))?;
                answer.map_err(Error)
            }
            Err(RecvTimeoutError::Timeout) => fail!("it was still running after {} s", LIMIT.as_secs()),
            Err(RecvTimeoutError::Disconnected) => {
                let status = self.child.wait().map_or_else(|e| e.to_string(), |status| status.to_string());
                fail!("it needed too much memory, or broke the interpreter ({status})")
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The other process: answers each line it is asked with one line, until there are no more.
pub fn serve() -> ExitCode {
    memory::cap(MEMORY);
    #[cfg(unix)]
    // SAFETY: this only says that no core is wanted if it runs out of memory.
    unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 });
    }
    let mut lines = std::io::stdin().lock().lines().map_while(|line| line.ok());
    let Some(load) = lines.next().and_then(|line| serde_json::from_str::<Load>(&line).ok()) else {
        return ExitCode::from(2);
    };
    let interpreter = interpreter::Interpreter::load(&load.root, &load.files);
    if !answer(&interpreter.as_ref().map(|i| i.rules()).map_err(|e| e.0.clone())) {
        return ExitCode::from(2);
    }
    let Ok(interpreter) = interpreter else { return ExitCode::SUCCESS };
    for line in lines {
        let Ok(call) = serde_json::from_str::<Call>(&line) else { return ExitCode::from(2) };
        if !answer(&interpreter.call(call).map_err(|e| e.0)) {
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn answer<T: Serialize>(answer: &std::result::Result<T, String>) -> bool {
    let Ok(text) = serde_json::to_string(answer) else { return false };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").and_then(|()| out.flush()).is_ok()
}
