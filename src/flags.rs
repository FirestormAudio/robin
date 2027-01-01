//! What Robin has to know about the flags of compilers.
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
/// tried against each compiler by the test `ignorable_flags_are_safe`; any other flag counts.
fn ignorable(flag: &str) -> bool {
    let passed_on = ["-Wp,", "-Wa,", "-Wl,"].iter().any(|p| flag.starts_with(p));
    (flag.starts_with("-W") && !passed_on)
        || flag == "-fcolor-diagnostics"
        || flag.starts_with("-fdiagnostics-")
        || flag.starts_with("-fmessage-length=")
}

/// The flags of `flags` that a BMI must share with its importer. Leaves out those known not to matter.
pub fn context_flags(flags: &[String]) -> Vec<String> {
    split(flags).0
}

/// Those flags, and the ones known not to matter.
pub fn split(flags: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut kept, mut left_out) = (Vec::new(), Vec::new());
    let mut value = false;
    for flag in flags {
        let to = if value || !ignorable(flag) { &mut kept } else { &mut left_out };
        to.push(flag.clone());
        value = !value && TAKES_VALUE.contains(&flag.as_str());
    }
    (kept, left_out)
}

/// Whether `flag` includes a file before the source, which it names itself or in the next argument.
pub fn includes_file(flag: &str) -> bool {
    let is = |long: &str| flag.strip_prefix(long).is_some_and(|rest| rest.is_empty() || rest.starts_with('='));
    let joined = ["-include", "-imacros"].iter().any(|f| flag.starts_with(f)) && !flag.starts_with("-include-pch");
    joined || is("--include") || is("--imacros")
}

/// Flags of compilers and linkers that name a file to write, without their dashes. It comes after a `=` or as the next
/// argument.
const WRITES: [&str; 10] = [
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
];
/// Those that only take one after a `=`.
const MAY_WRITE: [&str; 5] =
    ["ftime-trace", "time-trace", "time-trace-file", "thinlto-index-only", "print-archive-stats"];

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
        // GCC's flags for reports, of which there are many. Clang knows none of them.
        let is_report = ["-fopt-info", "-fdump-", "-fdiagnostics-add-output=", "-fdiagnostics-set-output="]
            .iter()
            .any(|f| part.starts_with(f));
        let (flag, value) = part.split_once('=').map_or((part, None), |(flag, value)| (flag, Some(value)));
        let name = part.starts_with('-').then(|| flag.trim_start_matches('-'));
        if name.is_some_and(|name| WRITES.contains(&name)) {
            writes = value.is_none();
        } else if name.is_some_and(|name| MAY_WRITE.contains(&name)) {
            // It has all it wants.
        } else if !is_value && !is_text && !is_report {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_flag_writes_is_not_read_but_the_next_is() {
        let read = |args: &[&str]| -> Vec<String> {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            may_read(&args).into_iter().map(String::from).collect()
        };
        assert_eq!(read(&["-ftime-trace", "-fprofile-use=a"]), ["-fprofile-use=a"]);
        assert_eq!(read(&["-ftime-trace=x", "-Wl,--time-trace,-Ta"]), ["-Ta"]);
        assert_eq!(read(&["-Wl,-Map,x,b.ld", "-o", "y", "-MF", "z"]), ["b.ld"]);
        assert_eq!(
            read(&["-fopt-info-vec=x", "-fopt-info=x", "-fdump-tree-all=x", "-fprofile-use=a"]),
            ["-fprofile-use=a"]
        );
        assert_eq!(read(&["-fdiagnostics-add-output=sarif:file=x", "-fdiagnostics-set-output=text:file=x"]), [""; 0]);
        assert_eq!(read(&["-Wl,-Map=x", "-Wl,--thinlto-index-only", "c.o"]), ["c.o"]);
    }
}
