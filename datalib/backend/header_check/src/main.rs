//! `header_check --rust <file.rs> --header <path> --out <file.c>
//! [--bindings] [--c-name Rust=c] [--skip <name>]`: writes the C file
//! that compiles only if the Rust file's C declarations match the header.

use std::process::ExitCode;

use datalib_header_check::{c_source, plan, Options};

// A build action's one line on stderr; there is no progress bar.
#[allow(clippy::disallowed_macros)]
fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("header_check: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let mut rust = None;
    let mut out = None;
    let mut headers = Vec::new();
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} takes a value"));
        match flag.as_str() {
            "--rust" => rust = Some(value()?),
            "--out" => out = Some(value()?),
            "--header" => headers.push(value()?),
            "--bindings" => options.bindings = true,
            "--skip" => options.skip.push(value()?),
            "--c-name" => {
                let pair = value()?;
                let (rust, c) = pair
                    .split_once('=')
                    .ok_or(format!("--c-name {pair}: want Rust=c"))?;
                options.c_names.insert(rust.to_string(), c.to_string());
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let rust = rust.ok_or("--rust is required")?;
    let out = out.ok_or("--out is required")?;
    let text = std::fs::read_to_string(&rust).map_err(|e| format!("read {rust}: {e}"))?;
    let file = syn::parse_file(&text).map_err(|e| format!("parse {rust}: {e}"))?;
    let plan = plan(&file, &options).map_err(|e| format!("{rust}: {e}"))?;
    if plan.checks.is_empty() {
        return Err(format!("{rust} declares nothing to check"));
    }
    std::fs::write(&out, c_source(&headers, &plan)).map_err(|e| format!("write {out}: {e}"))
}
