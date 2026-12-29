//! `datalib-sandbox-exec`: starts one program held, on Windows, and ends
//! as it ends. `src/windows.rs` says what the two holds are and puts the
//! permissions on the files; this puts the hold on the process.
//!
//! ```text
//! datalib-sandbox-exec container <name> <capability> <program> <argument>…
//! datalib-sandbox-exec level <program> <argument>…
//! ```
//!
//! The program runs in a Job Object whose one handle is this process's, so
//! whatever ends this process ends the program and all it started.

#[cfg(windows)]
mod held;

#[cfg(windows)]
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match held::run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "datalib-sandbox-exec: {e}");
            std::process::exit(126);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    std::process::exit(126);
}
