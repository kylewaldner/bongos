//! `--person-proof <plan document>`: the proof of a person a person's own command acquires for
//! the statement of a headless plan (`github set-up`, `github regenerate`, `github switch`). The
//! command line starts the app's executable so, with its standard input and error left at the
//! person's terminal (pairing reads and prints there) and its standard output read back.
//!
//! The process is a [`ProcessKind::PersonCommand`](bongos_approvals::window::ProcessKind): it
//! registers no signer, never makes a key, and signs only the statement it is given, with this
//! machine's keyring or by pairing at the terminal
//! ([`bongos_hosted_setup::person::acquire_for_plan`]). It writes nothing. It prints one JSON line
//! `{"line": <signed proof line>, "mode": <mode line>}` and exits 0, or `{"refused": <text>}` and
//! exits 1. The command line names the flag as `--person-proof` too.

use std::collections::HashMap;
use std::io::Write as _;
use std::process;
use std::sync::Arc;

use bongos_approvals::StdioTerminal;
use bongos_approvals::approvals_dir;
use bongos_approvals::approvers::FileApprovers;
use bongos_approvals::keys::SystemKeyStore;
use bongos_hosted_setup::person::{AcquiredProof, PersonInputs, acquire_for_plan, approver_of};
use serde_json::{Value, json};

/// The flag that starts this mode; the plan document follows it.
pub const FLAG: &str = "--person-proof";

/// The plan document, when `args` (the arguments after the program name) start this mode.
pub fn requested(args: &[String]) -> Option<&str> {
    match args {
        [flag, plan] if flag == FLAG => Some(plan),
        _ => None,
    }
}

/// The line the mode prints for `result`, and its exit code.
pub fn answer(result: Result<AcquiredProof, String>) -> (i32, String) {
    match result {
        Ok(proof) => (
            0,
            json!({ "line": proof.line, "mode": proof.mode }).to_string(),
        ),
        Err(refusal) => (1, json!({ "refused": refusal }).to_string()),
    }
}

fn finish(result: Result<AcquiredProof, String>) -> ! {
    let (code, answer) = answer(result);
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{answer}")
        .and_then(|()| stdout.flush())
        .ok();
    process::exit(code)
}

/// Acquires the proof for the statement of `plan` (the plan document as JSON text) in a headless
/// app, prints it and exits.
pub fn run(plan: &str) -> ! {
    let plan: Value = match serde_json::from_str(plan) {
        Ok(plan) => plan,
        Err(error) => finish(Err(format!(
            "Refused: the plan document does not parse: {error}."
        ))),
    };
    let app = gpui_platform::headless();
    app.run(move |cx| {
        bongos_approvals::window::init_person_command(cx);
        let store = SystemKeyStore::new(cx);
        // An approvals directory that cannot be read trusts no one.
        let trusted = FileApprovers::load(&approvals_dir(paths::data_dir())).unwrap_or_default();
        let env: HashMap<String, String> = std::env::vars().collect();
        let inputs = PersonInputs {
            terminal: Arc::new(StdioTerminal),
            trusted: Arc::new(trusted),
            approver: approver_of(&env),
            env,
            now: chrono::Utc::now(),
        };
        cx.spawn(async move |_| finish(acquire_for_plan(&plan, &store, inputs).await))
            .detach();
    });
    process::exit(1)
}
