//! What Robin has to know about clang's flags.
use crate::{Result, fail};

/// Flags whose value is the next argument, which must stay with them.
pub const TAKES_VALUE: [&str; 12] = [
    "-Xclang",
    "-Xpreprocessor",
    "-Xassembler",
    "-Xlinker",
    "-mllvm",
    "-include",
    "-imacros",
    "--include",
    "--imacros",
    "-include-pch",
    "-isystem",
    "-idirafter",
];

/// Whether a BMI may be built without `flag` though its importer has it, or the other way round. Every flag here is
/// tried against clang by the test `ignorable_flags_are_safe`; any other flag counts.
fn ignorable(flag: &str) -> bool {
    let passed_on = ["-Wp,", "-Wa,", "-Wl,"].iter().any(|p| flag.starts_with(p));
    (flag.starts_with("-W") && !passed_on)
        || flag == "-fcolor-diagnostics"
        || flag.starts_with("-fdiagnostics-")
        || flag.starts_with("-fmessage-length=")
}

/// The flags of `flags` that a BMI must share with its importer. Leaves out those known not to matter.
pub fn context_flags(flags: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut value = false;
    for flag in flags {
        if value || !ignorable(flag) {
            kept.push(flag.clone());
        }
        value = !value && TAKES_VALUE.contains(&flag.as_str());
    }
    kept
}

/// Whether `flag` includes a file before the source, which it names itself or in the next argument.
pub fn includes_file(flag: &str) -> bool {
    let is = |long: &str| flag.strip_prefix(long).is_some_and(|rest| rest.is_empty() || rest.starts_with('='));
    let joined = ["-include", "-imacros"].iter().any(|f| flag.starts_with(f)) && !flag.starts_with("-include-pch");
    joined || is("--include") || is("--imacros")
}

/// Flags of compilers and linkers that name a file to write, without their dashes.
const WRITES: [&str; 14] = [
    "o",
    "Map",
    "map",
    "MF",
    "MJ",
    "dependency-file",
    "dependency_info",
    "out-implib",
    "reproduce",
    "serialize-diagnostics",
    "ftime-trace",
    "time-trace",
    "time-trace-file",
    "thinlto-index-only",
];

/// The arguments in `args`, with those that a `-Wl,` or an `-Xlinker` passes on by themselves.
pub fn parts(args: &[String]) -> Vec<&str> {
    let passed = |arg| -> Vec<&str> {
        match str::strip_prefix(arg, "-Wl,") {
            Some(flags) => flags.split(',').collect(),
            None => vec![arg],
        }
    };
    args.iter().filter(|arg| *arg != "-Xlinker").flat_map(|arg| passed(arg)).collect()
}

/// Those of `args` that may name a file to read, for the linker too.
pub fn may_read(args: &[String]) -> Vec<&str> {
    let mut found = Vec::new();
    let mut writes = false;
    for part in parts(args) {
        let is_value = std::mem::take(&mut writes);
        // `-DX=file` is only text, and `-Wx=y` takes no files.
        let is_text = ["-D", "-U", "-W", "-fmodule-file=", "-fmodule-output="].iter().any(|f| part.starts_with(f));
        let (flag, value) = part.split_once('=').map_or((part, None), |(flag, value)| (flag, Some(value)));
        if part.starts_with('-') && WRITES.contains(&flag.trim_start_matches('-')) {
            writes = value.is_none();
        } else if !is_value && !is_text {
            found.push(part);
        }
    }
    found
}

/// Flags that stand for others would hide those from Robin, which has to know them to tell modules apart.
pub fn refuse_indirect(flag: &str) -> Result<()> {
    if flag.starts_with('@') || flag.starts_with("--config") {
        fail!("the flag `{flag}` takes more flags from a file; list them in robin.toml instead");
    }
    Ok(())
}
