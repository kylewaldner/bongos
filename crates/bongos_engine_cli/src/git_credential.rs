//! `--git-credential <NAME> <operation>`: git's credential-helper protocol, answered from an
//! environment variable. A repository configures `credential.helper` as
//! `!<this executable> --git-credential <NAME>`; git appends the operation and writes the request
//! (`key=value` lines) on standard input.
//!
//! For `get` the answer is `username=x-access-token` and `password=` the value of `NAME`. An
//! empty or unset `NAME` prints nothing and exits 1, so git fails loudly instead of trying
//! without a credential. `store`, `erase` and any other operation are ignored (exit 0, no
//! output), as the protocol asks of a helper. The value is written to standard output only, and
//! only for `get`.

use std::io::{self, BufRead, Write};

use bongos_engine_protocol::exit::ExitClass;

/// The flag that starts this mode.
pub const FLAG: &str = "--git-credential";

/// The user name git sends with the token.
pub const USERNAME: &str = "x-access-token";

/// The helper's request: the variable to answer from and the operation git asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub variable: String,
    pub operation: Option<String>,
}

/// What `args` (without the program name) ask of this mode: `None` when they do not start with
/// [`FLAG`], `Some(Err(message))` when the variable name is missing.
pub fn parse(args: &[String]) -> Option<Result<Request, String>> {
    let (first, rest) = args.split_first()?;
    if first != FLAG {
        return None;
    }
    let Some((variable, rest)) = rest.split_first() else {
        return Some(Err(format!("{FLAG} needs an environment variable name")));
    };
    if variable.is_empty() {
        return Some(Err(format!("{FLAG} needs an environment variable name")));
    }
    Some(Ok(Request {
        variable: variable.clone(),
        operation: rest.first().cloned(),
    }))
}

/// Answers `request`: reads git's `key=value` lines from `input` (up to a blank line or the
/// end), looks the variable up with `lookup`, writes the answer to `output` and returns the
/// exit code.
pub fn answer(
    request: &Request,
    input: &mut dyn BufRead,
    lookup: &dyn Fn(&str) -> Option<String>,
    output: &mut dyn Write,
) -> i32 {
    // Git writes the whole request before it reads; reading it all keeps git from a broken pipe.
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.trim_end_matches(['\r', '\n']).is_empty() => break,
            Ok(_) => {}
        }
    }
    if request.operation.as_deref() != Some("get") {
        return 0;
    }
    let token = lookup(&request.variable).unwrap_or_default();
    if token.is_empty() || token.contains(['\n', '\r', '\0']) {
        return 1;
    }
    let written =
        write!(output, "username={USERNAME}\npassword={token}\n").and_then(|()| output.flush());
    if written.is_err() { 1 } else { 0 }
}

/// Runs this mode on the process's standard streams and environment, then exits, when the
/// arguments (without the program name) start with [`FLAG`]; returns otherwise.
pub fn run_if_invoked(program: &str, args: &[String]) {
    let Some(request) = parse(args) else {
        return;
    };
    let code = match request {
        Ok(request) => {
            let lookup = |name: &str| std::env::var(name).ok();
            answer(
                &request,
                &mut io::stdin().lock(),
                &lookup,
                &mut io::stdout().lock(),
            )
        }
        Err(message) => {
            // The message names the flag only, never a value.
            eprintln!("{program}: {message}");
            ExitClass::Usage.code()
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn request(operation: Option<&str>) -> Request {
        Request {
            variable: "HOSTED_TOKEN".to_string(),
            operation: operation.map(str::to_string),
        }
    }

    /// Answers `request` with git's usual request on standard input and `value` as the variable.
    fn run(request: &Request, value: Option<&str>) -> (i32, String) {
        let mut input = io::Cursor::new(b"protocol=https\nhost=github.com\n\n".to_vec());
        let lookup = |name: &str| {
            assert_eq!(name, "HOSTED_TOKEN");
            value.map(str::to_string)
        };
        let mut output = Vec::new();
        let code = answer(request, &mut input, &lookup, &mut output);
        (code, String::from_utf8(output).unwrap())
    }

    #[test]
    fn get_answers_with_the_variable() {
        let (code, output) = run(&request(Some("get")), Some("tok-123"));
        assert_eq!(code, 0);
        assert_eq!(output, "username=x-access-token\npassword=tok-123\n");
    }

    #[test]
    fn store_erase_and_unknown_operations_are_ignored() {
        for operation in [Some("store"), Some("erase"), Some("frobnicate"), None] {
            let (code, output) = run(&request(operation), Some("tok-123"));
            assert_eq!((code, output.as_str()), (0, ""), "{operation:?}");
        }
    }

    #[test]
    fn get_with_an_empty_or_unset_variable_fails() {
        for value in [None, Some(""), Some("two\nlines")] {
            let (code, output) = run(&request(Some("get")), value);
            assert_eq!((code, output.as_str()), (1, ""), "{value:?}");
        }
    }

    #[test]
    fn parse_reads_the_variable_and_the_operation() {
        assert_eq!(parse(&strings(&["run", "x"])), None);
        assert_eq!(parse(&[]), None);
        assert_eq!(
            parse(&strings(&["--git-credential", "HOSTED_TOKEN", "get"])),
            Some(Ok(request(Some("get"))))
        );
        assert_eq!(
            parse(&strings(&["--git-credential", "HOSTED_TOKEN"])),
            Some(Ok(request(None)))
        );
        assert!(matches!(
            parse(&strings(&["--git-credential"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse(&strings(&["--git-credential", ""])),
            Some(Err(_))
        ));
    }
}
