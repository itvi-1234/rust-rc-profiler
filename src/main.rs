use std::ffi::OsString;
use std::io::Write;

/// Stack size of the thread that does the work: 256 MiB of address space,
/// used only as deep as the code being read needs.
const STACK_BYTES: usize = 256 * 1024 * 1024;

fn main() {
    // `cli::run` reports a panic as an `internal` error in the normal error
    // format, so the default panic message is only shown when a backtrace is
    // asked for.
    if std::env::var_os("RUST_BACKTRACE").is_none() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Parsing and reading Rust source recurses once per level of nesting. The
    // source is checked for very deep nesting first; the large stack leaves
    // ample room for everything that passes that check.
    let worker = std::thread::Builder::new()
        .name("rc-profiler-rust".to_owned())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let stdout = std::io::stdout();
            let stderr = std::io::stderr();
            let mut out = stdout.lock();
            let mut err = stderr.lock();
            let code = runtimeconditions_rust_profiler::cli::run(&args, &mut out, &mut err);
            let _ = out.flush();
            let _ = err.flush();
            code
        });
    let code = match worker.map(|handle| handle.join()) {
        Ok(Ok(code)) => code,
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "{}: error: internal: the profiler could not run",
                runtimeconditions_rust_profiler::error::command_name()
            );
            1
        }
    };
    std::process::exit(code);
}
