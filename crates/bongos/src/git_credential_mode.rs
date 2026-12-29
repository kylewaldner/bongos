//! `bongos --git-credential <NAME> <operation>`: git's credential-helper protocol, so the push
//! the app starts for the hosted setup can name this executable as its helper. The mode runs
//! before argument parsing, settings and UI; the answer comes from the environment variable.

use std::io::BufRead;
use std::io::Write;

/// `Some(exit code)` when `args` (without the program name) start with the flag, after
/// answering on `out`; `None` for any other arguments.
pub fn answer_if_invoked(
    args: &[String],
    stdin: &mut dyn BufRead,
    lookup: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn Write,
) -> Option<i32> {
    match bongos_engine_cli::git_credential::parse(args)? {
        Ok(request) => Some(bongos_engine_cli::git_credential::answer(
            &request, stdin, lookup, out,
        )),
        Err(message) => {
            // The message names the flag only, never a value.
            eprintln!("bongos: {message}");
            Some(2)
        }
    }
}

/// Answers git on the process's standard streams and exits, when the arguments start with
/// `--git-credential`; returns otherwise.
pub fn run_if_invoked() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let lookup = |name: &str| std::env::var(name).ok();
    let code = answer_if_invoked(
        &args,
        &mut std::io::stdin().lock(),
        &lookup,
        &mut std::io::stdout().lock(),
    );
    if let Some(code) = code {
        std::process::exit(code);
    }
}

#[cfg(test)]
#[path = "git_credential_mode_tests.rs"]
mod tests;
