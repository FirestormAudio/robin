pub mod budget;
pub mod cache;
pub mod cli;
pub mod compiler;
pub mod exec;
pub mod fetch;
pub mod files;
pub mod fix;
pub mod flags;
pub mod graph;
pub mod layout;
pub mod manifest;
pub mod process;
pub mod progress;
pub mod resolve;
pub mod rules;
pub mod scan;
pub mod schedule;
pub mod std_provider;
pub mod test;
pub mod thin;
pub mod tidy;
pub mod toolchain;
pub mod trim;
pub mod why;

/// A failure, worded for the person running the build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Shorthand for `Err(Error(format!(..)))`.
#[macro_export]
macro_rules! fail {
    ($($arg:tt)*) => { return Err($crate::Error(format!($($arg)*))) };
}
