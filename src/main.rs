fn main() -> std::process::ExitCode {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == robin::rules::ARGUMENT) {
        return robin::rules::serve();
    }
    robin::cli::main()
}
