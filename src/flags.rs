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
    ["-include", "-imacros", "--include", "--imacros"].iter().any(|f| flag.starts_with(f))
        && !flag.starts_with("-include-pch")
}

/// Flags that stand for others would hide those from Robin, which has to know them to tell modules apart.
pub fn refuse_indirect(flag: &str) -> Result<()> {
    if flag.starts_with('@') || flag.starts_with("--config") {
        fail!("the flag `{flag}` takes more flags from a file; list them in robin.toml instead");
    }
    Ok(())
}
