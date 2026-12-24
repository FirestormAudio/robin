//! What a terminal shows while a run goes on: one line below its messages, saying how far it is and what it does.
use std::io::{IsTerminal, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct Line {
    /// Whether there is a terminal to show it.
    on: bool,
    /// What is on the terminal now.
    shown: String,
    total: usize,
    done: usize,
    /// What is being done, the oldest first.
    doing: Vec<(u64, String, Instant)>,
    next: u64,
}

static LINE: Mutex<Line> =
    Mutex::new(Line { on: false, shown: String::new(), total: 0, done: 0, doing: Vec::new(), next: 0 });

const EVERY: Duration = Duration::from_millis(100);
/// An action that takes at least this long is shown with its time.
const LONG: Duration = Duration::from_secs(5);

fn line() -> MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shows progress from now on, if someone watches.
pub fn start() {
    let is_dumb = std::env::var_os("TERM").is_some_and(|term| term == "dumb");
    if !std::io::stderr().is_terminal() || is_dumb || !takes_codes() {
        return;
    }
    line().on = true;
    // It does nothing but draw, so it may end with the process at any moment.
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(EVERY);
            line().draw();
        }
    });
}

/// Prints a message, which stays.
pub fn say(text: &str) {
    let mut line = line();
    line.clear();
    eprintln!("{text}");
}

/// Goes on with `total` things to do, none of which is done. With 0, there is nothing to show.
pub fn begin(total: usize) {
    let mut line = line();
    (line.total, line.done) = (total, 0);
    if total == 0 {
        line.doing.clear();
        line.clear();
    }
}

pub fn done_one() {
    line().done += 1;
}

/// Something is being done until this is dropped.
pub struct Doing(u64);

pub fn doing(what: String) -> Doing {
    let mut line = line();
    line.next += 1;
    let id = line.next;
    line.doing.push((id, what, Instant::now()));
    Doing(id)
}

impl Drop for Doing {
    fn drop(&mut self) {
        line().doing.retain(|(id, ..)| *id != self.0);
    }
}

impl Line {
    fn text(&self) -> String {
        let count = if self.total > 0 { format!("[{}/{}] ", self.done, self.total) } else { String::new() };
        let Some((_, what, since)) = self.doing.first() else { return count };
        let time = since.elapsed();
        let time = if time < LONG { String::new() } else { format!(" ({} s)", time.as_secs()) };
        let more = if self.doing.len() > 1 { format!(", and {} more", self.doing.len() - 1) } else { String::new() };
        format!("{count}{what}{time}{more}")
    }

    fn draw(&mut self) {
        let text = self.text();
        if text != self.shown {
            // The terminal cuts it off rather than going on in the next line.
            let _ = write!(std::io::stderr().lock(), "{}", format_args!("\r\x1b[K\x1b[?7l{text}\x1b[?7h"));
            self.shown = text;
        }
    }

    fn clear(&mut self) {
        if !self.shown.is_empty() {
            let _ = write!(std::io::stderr().lock(), "\r\x1b[K");
            self.shown.clear();
        }
    }
}

/// Whether the terminal understands the codes above.
#[cfg(not(windows))]
fn takes_codes() -> bool {
    true
}

#[cfg(windows)]
fn takes_codes() -> bool {
    use windows_sys::Win32::System::Console::*;
    let mut mode = 0;
    // SAFETY: the handle is the process's own, and `mode` outlives the call.
    unsafe {
        let console = GetStdHandle(STD_ERROR_HANDLE);
        GetConsoleMode(console, &mut mode) != 0
            && SetConsoleMode(console, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}
