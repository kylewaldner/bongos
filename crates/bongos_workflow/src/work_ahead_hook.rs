//! The work-ahead hook mode: `bongos --work-ahead-hook <try dir>`, which the Claude CLI runs
//! before every tool call (`PreToolUse`) and when the agent stops (`Stop`) in a try of a leaf a
//! lane works ahead of its parent ([`crate::runner_claude::WorkAheadHook`]).
//!
//! [`run_if_invoked`] is called at the top of `main`, beside the policy hook's, before any GPUI,
//! settings or store. It reads the event on standard input, answers with [`run`] and exits. For
//! now [`run`] answers nothing: the call is allowed (exit 0, no output).

use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::path::Path;

pub use bongos_unattended_model::enforcement::WORK_AHEAD_HOOK_FLAG as HOOK_FLAG;
use bongos_unattended_model::hook::HookOutput;

/// What the hook answers to `input`, the event the CLI wrote, for the try whose record directory
/// is `try_dir`: nothing (allow, exit 0, no output).
pub fn run(_try_dir: &Path, _input: &str) -> HookOutput {
    HookOutput::default()
}

/// Runs the hook mode and exits when this process was started as
/// `bongos --work-ahead-hook <try dir>`; returns at once otherwise.
pub fn run_if_invoked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(HOOK_FLAG)) {
        return;
    }
    let mut input = String::new();
    // An unreadable event stays empty; the hook answers nothing either way.
    let _ = std::io::stdin().read_to_string(&mut input);
    let try_dir = args.next().unwrap_or_default();
    let output = run(Path::new(&try_dir), &input);
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(output.stdout.as_bytes());
    let _ = stdout.flush();
    let mut stderr = std::io::stderr();
    let _ = stderr.write_all(output.stderr.as_bytes());
    let _ = stderr.flush();
    std::process::exit(output.code);
}
