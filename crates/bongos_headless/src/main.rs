//! `bongos-headless`: bongos without a display. Only `--version` works so far; every other
//! invocation says the command is not available yet.

use std::io::Write as _;
use std::process::ExitCode;

/// What one invocation prints and the code it exits with.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Outcome {
    stdout: String,
    stderr: String,
    code: u8,
}

const PROGRAM: &str = "bongos-headless";

/// Exit code for an invocation that names nothing this build can do yet.
const NOT_AVAILABLE: u8 = 2;

/// Decides what an invocation does from its arguments (without the program name).
fn dispatch(args: &[String]) -> Outcome {
    match args {
        [only] if only == "--version" => Outcome {
            stdout: format!("{}\n", bongos_version::version_line(PROGRAM)),
            stderr: String::new(),
            code: 0,
        },
        [] => not_available("no command given"),
        [first, ..] => not_available(&format!("`{}`", args_text(first, args.len()))),
    }
}

fn args_text(first: &str, count: usize) -> String {
    if count > 1 {
        format!("{first} ...")
    } else {
        first.to_string()
    }
}

fn not_available(what: &str) -> Outcome {
    Outcome {
        stdout: String::new(),
        stderr: format!(
            "{PROGRAM}: {what}: this command is not available yet; only --version works\n"
        ),
        code: NOT_AVAILABLE,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = dispatch(&args);
    // A closed stdout or stderr is not worth a panic; the exit code still says what happened.
    std::io::stdout().write_all(outcome.stdout.as_bytes()).ok();
    std::io::stderr().write_all(outcome.stderr.as_bytes()).ok();
    ExitCode::from(outcome.code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Outcome {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        dispatch(&args)
    }

    #[test]
    fn version_prints_the_version_line_and_exits_zero() {
        let outcome = run(&["--version"]);
        assert_eq!(
            outcome.stdout,
            format!("{}\n", bongos_version::version_line("bongos-headless"))
        );
        assert!(outcome.stdout.starts_with("bongos-headless "));
        assert_eq!(outcome.stderr, "");
        assert_eq!(outcome.code, 0);
    }

    fn assert_not_available(args: &[&str], shown: &str) {
        let outcome = run(args);
        assert_eq!(outcome.stdout, "", "{args:?}");
        assert_eq!(
            outcome.stderr,
            format!(
                "bongos-headless: {shown}: this command is not available yet; only --version works\n"
            ),
            "{args:?}"
        );
        assert_eq!(outcome.code, 2, "{args:?}");
    }

    #[test]
    fn no_arguments_is_not_available() {
        assert_not_available(&[], "no command given");
    }

    #[test]
    fn a_command_word_is_not_available() {
        assert_not_available(&["run"], "`run`");
    }

    #[test]
    fn an_unknown_flag_is_not_available() {
        assert_not_available(&["--frobnicate"], "`--frobnicate`");
    }

    #[test]
    fn version_with_extra_arguments_is_not_available() {
        assert_not_available(&["--version", "run"], "`--version ...`");
        assert_not_available(&["--version", "--version"], "`--version ...`");
    }
}
